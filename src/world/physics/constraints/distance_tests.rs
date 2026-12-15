use crate::{Engine, Options, PhysicsSolver, RunContext, lua, scheduler, world::tests::run};

fn scene(solver: Option<PhysicsSolver>) -> (mlua::Lua, std::rc::Rc<Engine>) {
    let opts = Options { physics: true, physics_solver: solver, mode: "play".into(),
        run_context: RunContext::Server, ..Options::default() };
    let engine = Engine::new(opts).unwrap();
    let vm = mlua::Lua::new();
    lua::start(&vm, &engine).unwrap();
    super::super::set_test_clock(&engine, Some(1), None);
    run(&vm, &engine, r#"
        workspace.Gravity = 0
        function shared.fixture(kind, x, z)
            local p = Instance.new("Part")
            p.Name, p.Size, p.Position = "Load", Vector3.one, Vector3.new(x, 100, z)
            p.CustomPhysicalProperties = PhysicalProperties.new(1, 0, 0)
            p.CanCollide, p.Parent = false, workspace
            local a = Instance.new("Part")
            a.Name, a.Size, a.Position = "Support", Vector3.one, Vector3.new(x, 100, 0)
            a.Anchored, a.CanCollide, a.Parent = true, false, workspace
            local j = Instance.new(kind)
            j.Attachment0 = Instance.new("Attachment", a)
            j.Attachment1 = Instance.new("Attachment", p)
            j.Parent = p
            return p, j
        end
    "#);
    (vm, engine)
}

fn frame(vm: &mlua::Lua, engine: &std::rc::Rc<Engine>) {
    scheduler::step(vm, engine, Some(1.0 / 60.0)).unwrap();
}

#[test]
fn two_taut_ropes_keep_a_light_link_between_its_pin_and_load() {
    let (vm, engine) = scene(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        workspace.Gravity = 196.2
        local function part(x, y, density, anchored)
            local p = Instance.new("Part")
            p.Size, p.Position = Vector3.one, Vector3.new(x, y, 0)
            p.CustomPhysicalProperties = PhysicalProperties.new(density, 0, 0)
            p.Anchored, p.CanCollide, p.Parent = anchored, false, workspace
            return p
        end
        local function rope(a, b)
            local c = Instance.new("RopeConstraint")
            c.Attachment0 = Instance.new("Attachment", a)
            c.Attachment1 = Instance.new("Attachment", b)
            c.Length = (a.Position - b.Position).Magnitude
            c.Parent = a
        end
        shared.pin = part(0, 20, 1, true)
        shared.link = part(0.5, 19, 0.25, false)
        shared.load = part(0.5, 16, 4, false)
        rope(shared.pin, shared.link)
        rope(shared.link, shared.load)
    "#);
    for _ in 0..12 {
        frame(&vm, &engine);
        run(&vm, &engine, r#"
            assert((shared.pin.Position - shared.link.Position).Magnitude < 1.3)
            assert((shared.link.Position - shared.load.Position).Magnitude < 3.2)
        "#);
    }
}

#[test]
fn torsion_stop_retains_the_impact_multiplier_for_its_release_step() {
    let (vm, engine) = scene(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        local p, joint = shared.fixture("TorsionSpringConstraint", 0, 0)
        joint.Stiffness, joint.Damping, joint.MaxTorque = 0, 0, 10000
        joint.MaxAngle, joint.LimitsEnabled, joint.Restitution = 25, true, 0
        p.AssemblyAngularVelocity = 3 * Vector3.xAxis
        shared.tip = p
    "#);
    for _ in 0..10 { frame(&vm, &engine); }
    run(&vm, &engine, "assert(math.abs(shared.tip.AssemblyAngularVelocity.X) < 0.00001)");
    frame(&vm, &engine);
    run(&vm, &engine, r#"
        local speed = shared.tip.AssemblyAngularVelocity.X
        assert(math.abs(speed + 0.0106327) < 0.00001, tostring(speed))
    "#);
}

#[test]
fn torsion_limit_spellings_follow_the_selected_solver() {
    let (vm, engine) = scene(None);
    run(&vm, &engine, r#"
        shared.torsion = Instance.new("TorsionSpringConstraint")
        shared.torsion.LimitEnabled = true
        assert(shared.torsion.LimitEnabled and not shared.torsion.LimitsEnabled)
    "#);
    super::super::set_place_solver(&mut engine.state.borrow_mut(), 2);
    run(&vm, &engine, r#"
        assert(not shared.torsion.LimitEnabled)
        shared.torsion.LimitEnabled = true
        assert(shared.torsion.LimitsEnabled)
        shared.torsion.LimitsEnabled = false
        assert(not shared.torsion.LimitEnabled)
    "#);
}

#[test]
fn rod_length_read_and_change_signal_share_the_nextgen_minimum() {
    let (vm, engine) = scene(None);
    run(&vm, &engine, r#"
        shared.rod = Instance.new("RodConstraint")
        shared.rod.Length = 0.125
        assert(shared.rod.Length == 0.125)
    "#);
    super::super::set_place_solver(&mut engine.state.borrow_mut(), 2);
    run(&vm, &engine, r#"
        local minimum = Vector3.new(0.2, 0, 0).X
        assert(shared.rod.Length == minimum)
        shared.rod.Length = 0
        shared.lengthChanges = 0
        shared.rod:GetPropertyChangedSignal("Length"):Connect(function() shared.lengthChanges += 1 end)
        shared.rod.Length = 0.19
        assert(shared.rod.Length == minimum)
    "#);
    frame(&vm, &engine);
    run(&vm, &engine, r#"
        assert(shared.lengthChanges == 0)
        shared.rod.Length = 0.25
        assert(shared.rod.Length == 0.25)
    "#);
    frame(&vm, &engine);
    run(&vm, &engine, "assert(shared.lengthChanges == 1)");
}

#[test]
fn existing_rod_follows_place_solver_selection() {
    let (vm, engine) = scene(None);
    run(&vm, &engine, r#"
        shared.body, shared.rod = shared.fixture("RodConstraint", 0, 2)
        shared.rod.Length = 1
    "#);
    super::super::set_place_solver(&mut engine.state.borrow_mut(), 1);
    frame(&vm, &engine);
    run(&vm, &engine, "assert(shared.body.Position.Z == 2 and not shared.rod.Active)");
    super::super::set_place_solver(&mut engine.state.borrow_mut(), 2);
    for _ in 0..8 { frame(&vm, &engine); }
    run(&vm, &engine, r#"
        assert(shared.rod.Active and math.abs(shared.rod.CurrentDistance - 1) < 0.00005, tostring(shared.rod.CurrentDistance))
        assert(shared.body.AssemblyLinearVelocity.Magnitude < 0.0001)
    "#);
    super::super::set_place_solver(&mut engine.state.borrow_mut(), 1);
    run(&vm, &engine, "shared.body.AssemblyLinearVelocity = Vector3.zAxis * 6");
    for _ in 0..4 { frame(&vm, &engine); }
    run(&vm, &engine, "assert(not shared.rod.Active and shared.body.Position.Z > 1.3)");
}

#[test]
fn signed_rod_error_selects_the_shared_step_at_the_first_coarse_boundary() {
    let (vm, engine) = scene(Some(PhysicsSolver::NextGeneration));
    super::super::set_test_clock(&engine, Some(3), None);
    run(&vm, &engine, r#"
        workspace.Gravity = 24
        shared.ends = {}
        for i, error in {-0.19, -0.1875, 0.1875, 0.19} do
            local p, rod = shared.fixture("RodConstraint", 10 * i, 5 + error)
            local support = rod.Attachment0.Parent
            support.Anchored, rod.Length = false, 5
            support.CustomPhysicalProperties = p.CustomPhysicalProperties
            for _, part in {p, support} do
                part.AssemblyLinearVelocity = Vector3.xAxis * 12
                shared.ends[part] = if math.abs(error) > 0.1875 then 4 else 5
            end
        end
    "#);
    frame(&vm, &engine);
    run(&vm, &engine, r#"
        for part, ticks in shared.ends do
            assert(math.abs(part.AssemblyLinearVelocity.Y * -10 - ticks) < 0.0001)
        end
    "#);
}

#[test]
fn passive_rope_releases_after_catching_an_outward_load() {
    let (vm, engine) = scene(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        shared.loads = {}
        for i = 1, 2 do
            local p, r = shared.fixture("RopeConstraint", 10 * i, 5)
            if i == 2 then r.Attachment0, r.Attachment1 = r.Attachment1, r.Attachment0 end
            r.Length, r.Restitution = 5, 0
            shared.loads[i] = p
        end
    "#);
    for _ in 0..7 { frame(&vm, &engine); }
    run(&vm, &engine, "for _, p in shared.loads do p.AssemblyLinearVelocity = Vector3.zAxis * 5 end");
    frame(&vm, &engine);
    run(&vm, &engine, r#"
        for _, p in shared.loads do
            assert(math.abs(p.AssemblyLinearVelocity.Z + 0.1776700) < 0.00001, p.AssemblyLinearVelocity.Z)
        end
    "#);
}

#[test]
fn stationary_rope_recovers_excess_over_the_allowance_in_both_orders() {
    let (vm, engine) = scene(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        shared.ropes = {}
        for i = 1, 2 do
            local p, r = shared.fixture("RopeConstraint", 10 * i, 5.2)
            if i == 2 then r.Attachment0, r.Attachment1 = r.Attachment1, r.Attachment0 end
            r.Length, r.Restitution = 5, 0
            shared.ropes[i] = {p, r}
        end
    "#);
    for _ in 0..6 { frame(&vm, &engine); }
    run(&vm, &engine, r#"
        for _, pair in shared.ropes do
            assert(math.abs(pair[2].CurrentDistance - 5.05) < 0.0005, tostring(pair[2].CurrentDistance))
            assert(pair[1].AssemblyLinearVelocity.Magnitude < 0.00001)
        end
    "#);
}

#[test]
fn coincident_rod_retires_only_free_endpoints_of_an_enabled_connection() {
    let (vm, engine) = scene(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        shared.ends = {}
        for i, gap in {0, 0.0001, 0} do
            local load, rod = shared.fixture("RodConstraint", 10 * i, gap)
            rod.Length, rod.Enabled = 5, i ~= 3
            shared.ends[i] = {load, rod.Attachment0.Parent}
        end
    "#);
    frame(&vm, &engine);
    run(&vm, &engine, r#"
        for i, pair in shared.ends do
            assert((pair[1].Parent == nil) == (i == 1))
            assert(pair[2].Parent == workspace)
        end
    "#);
}

#[test]
fn damped_spring_keeps_its_preload_beyond_both_travel_limits() {
    // Measure the force on one free pair. Neighbouring moving pairs can
    // change the iterative solver's stopping point on a shared island.
    for (gap, expected) in [(2.75, 0.0546594579), (4.5, -0.1099399328), (5.25, -0.0546594579)] {
        let (vm, engine) = scene(Some(PhysicsSolver::NextGeneration));
        run(&vm, &engine, &format!("shared.gap = {gap}; shared.expected = {expected}"));
        run(&vm, &engine, r#"
            workspace.Gravity = 24
            local function endpoint(x)
                local part = Instance.new("Part")
                part.Size, part.Position = Vector3.one * 2, Vector3.new(x, 100, 4)
                part.CustomPhysicalProperties = PhysicalProperties.new(1, 0, 0)
                part.CanCollide, part.CanTouch, part.Parent = false, false, workspace
                part.AssemblyLinearVelocity = -12 * Vector3.yAxis
                return Instance.new("Attachment", part)
            end
            local first, second = endpoint(0), endpoint(shared.gap)
            local spring = Instance.new("SpringConstraint")
            spring.FreeLength, spring.Stiffness, spring.Damping = 4, 64, 256
            spring.MinLength, spring.MaxLength, spring.LimitsEnabled = 3, 5, true
            spring.Attachment0, spring.Attachment1, spring.Parent = first, second, workspace
            shared.left, shared.right = first.Parent, second.Parent
        "#);
        for _ in 0..2 { frame(&vm, &engine); }
        run(&vm, &engine, r#"
            local speed = (shared.right.AssemblyLinearVelocity - shared.left.AssemblyLinearVelocity).X
            assert(math.abs(speed - shared.expected) < 0.00001, tostring(speed))
        "#);
    }
}

/// r-engine public issue 102: only the Next Generation solver simulates a spring, rod, rope, torsion spring or plane constraint.
/// Under the legacy solver the run's unemulated report lists each one that would act, once however often it is edited; one
/// that is disabled, out of the Workspace or in a WorldModel is not listed, and under the Next Generation solver none is
#[test]
fn the_legacy_solver_lists_the_constraints_it_does_not_simulate() {
    let listed = |solver| {
        let (vm, engine) = scene(Some(solver));
        run(&vm, &engine, r#"
            local function made(kind, x, enabled, parent)
                local p, a = Instance.new("Part"), Instance.new("Part")
                p.Size, p.Position, p.CanCollide = Vector3.one, Vector3.new(x, 100, 2), false
                a.Size, a.Position, a.Anchored, a.CanCollide = Vector3.one, Vector3.new(x, 100, 0), true, false
                local j = Instance.new(kind)
                j.Attachment0, j.Attachment1 = Instance.new("Attachment", a), Instance.new("Attachment", p)
                j.Enabled = enabled
                j.Parent = p
                a.Parent, p.Parent = parent or workspace, parent or workspace
                return j
            end
            for i, kind in { "SpringConstraint", "SpringConstraint", "RodConstraint", "RopeConstraint", "TorsionSpringConstraint", "PlaneConstraint" } do
                made(kind, 3 * i, true)
            end
            made("SpringConstraint", 30, false)
            made("SpringConstraint", 33, true, game:GetService("ReplicatedStorage"))
            made("SpringConstraint", 36, true, Instance.new("WorldModel", workspace))
            shared.spring = workspace:FindFirstChildWhichIsA("SpringConstraint", true)
        "#);
        frame(&vm, &engine);
        run(&vm, &engine, "shared.spring.Stiffness = 50");
        frame(&vm, &engine);
        let used = engine.state.borrow().output.unemulated();
        used.into_iter().map(|used| (used.member, used.count)).collect::<Vec<_>>()
    };
    let note = |class: &str, count| (format!("Constraint.Active (a {class}, which only the Next Generation solver simulates)"), count);
    assert_eq!(listed(PhysicsSolver::Legacy), [note("SpringConstraint", 2), note("RodConstraint", 1), note("RopeConstraint", 1),
        note("TorsionSpringConstraint", 1), note("PlaneConstraint", 1)]);
    assert_eq!(listed(PhysicsSolver::NextGeneration), []);
}

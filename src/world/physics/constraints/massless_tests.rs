//! Studio 0.749 zz-probe/massless-kinds: a Massless part counts its mass while it carries an attachment of an enabled mechanical
//! constraint. A unit carrier welded to a Massless unit marker one stud along X reads AssemblyMass 1.4 (0.7 each), the marker's
//! GetMass 0.7 and the assembly's centre of mass 0.5 along X; with no such constraint 0.7, 0 and 0.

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
        local carrier = Instance.new("Part")
        carrier.Size, carrier.Position, carrier.CanCollide, carrier.RootPriority = Vector3.one, Vector3.zero, false, 127
        carrier.Parent = workspace
        local marker = Instance.new("Part")
        marker.Size, marker.Position, marker.CanCollide, marker.Massless = Vector3.one, Vector3.xAxis, false, true
        marker.Parent = workspace
        local weld = Instance.new("WeldConstraint")
        weld.Part0, weld.Part1, weld.Parent = carrier, marker, carrier
        local base = Instance.new("Part")
        base.Size, base.Position, base.Anchored, base.CanCollide = Vector3.one, Vector3.new(1, -3, 0), true, false
        base.Parent = workspace
        shared.carrier, shared.marker, shared.base = carrier, marker, base
        shared.a = Instance.new("Attachment", base)
        shared.a.Position = Vector3.new(0, 3, 0)
        shared.b = Instance.new("Attachment", marker)
        function shared.counted(counts, label)
            local mass, own, x = carrier.AssemblyMass, marker:GetMass(), carrier.AssemblyCenterOfMass.X
            local want = if counts then { 1.4, 0.7, 0.5 } else { 0.7, 0, 0 }
            assert(math.abs(mass - want[1]) < 1e-5 and math.abs(own - want[2]) < 1e-5 and math.abs(x - want[3]) < 1e-5,
                `{label}: AssemblyMass {mass}, GetMass {own}, centre {x}`)
        end
        function shared.rope()
            local c = Instance.new("RopeConstraint")
            c.Attachment0, c.Attachment1, c.Length = shared.a, shared.b, 50
            c.Parent = base
            return c
        end
    "#);
    (vm, engine)
}

fn frame(vm: &mlua::Lua, engine: &std::rc::Rc<Engine>) {
    scheduler::step(vm, engine, Some(1.0 / 60.0)).unwrap();
}

#[test]
fn a_massless_part_counts_while_an_enabled_constraint_attaches_to_it() {
    let (vm, engine) = scene(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        shared.counted(false, "bare attachment")
        shared.c = shared.rope()
        shared.counted(true, "rope")
    "#);
    frame(&vm, &engine);
    run(&vm, &engine, r#"
        shared.counted(true, "rope after a step")
        shared.c.Enabled = false
        shared.counted(false, "disabled")
        shared.c.Enabled = true
        shared.counted(true, "enabled again")
        shared.c.Attachment1 = nil
        shared.counted(false, "Attachment1 cleared")
        shared.c.Attachment1 = shared.b
        shared.counted(true, "Attachment1 again")
        shared.c.Attachment0, shared.c.Attachment1 = shared.b, shared.a
        shared.counted(true, "the marker as Attachment0")
        shared.b.Parent = shared.carrier
        shared.counted(false, "the attachment moved to the carrier")
        shared.b.Parent = shared.marker
        shared.counted(true, "the attachment back on the marker")
        shared.c:Destroy()
        shared.counted(false, "destroyed")
    "#);
    frame(&vm, &engine);
    run(&vm, &engine, r#"shared.counted(false, "destroyed after a step")"#);
}

#[test]
fn a_mover_or_a_rope_with_one_attachment_leaves_a_massless_part_massless() {
    let (vm, engine) = scene(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        local align = Instance.new("AlignPosition")
        align.Attachment0, align.Attachment1, align.MaxForce, align.Parent = shared.a, shared.b, 0, shared.base
        local rope = Instance.new("RopeConstraint")
        rope.Attachment1, rope.Length, rope.Parent = shared.b, 50, shared.base
        shared.counted(false, "AlignPosition and a one-ended rope")
        local hinge = Instance.new("HingeConstraint")
        hinge.Attachment0, hinge.Attachment1, hinge.Parent = shared.a, shared.b, shared.base
        shared.counted(true, "hinge")
        align:Destroy()
        shared.counted(true, "hinge without the mover")
    "#);
}

#[test]
fn a_carriers_mass_moves_its_assembly() {
    let (vm, engine) = scene(Some(PhysicsSolver::NextGeneration));
    run(&vm, &engine, r#"
        shared.rope()
        shared.carrier:ApplyImpulse(Vector3.new(1.4, 0, 0))
    "#);
    frame(&vm, &engine);
    run(&vm, &engine, r#"
        local v = shared.carrier.AssemblyLinearVelocity.X
        assert(math.abs(v - 1) < 1e-4, `velocity {v}`)
    "#);
}

#[test]
fn a_carrier_counts_only_under_the_next_generation_solver() {
    let (vm, engine) = scene(Some(PhysicsSolver::Legacy));
    run(&vm, &engine, r#"
        local hinge = Instance.new("HingeConstraint")
        hinge.Attachment0, hinge.Attachment1, hinge.Parent = shared.a, shared.b, shared.base
        shared.counted(false, "legacy hinge")
    "#);
    let (vm, engine) = scene(None);
    super::super::set_place_solver(&mut engine.state.borrow_mut(), 2);
    run(&vm, &engine, r#"
        local hinge = Instance.new("HingeConstraint")
        hinge.Attachment0, hinge.Attachment1, hinge.Parent = shared.a, shared.b, shared.base
        shared.counted(true, "next generation hinge")
    "#);
    super::super::set_place_solver(&mut engine.state.borrow_mut(), 1);
    run(&vm, &engine, r#"shared.counted(false, "switched to legacy")"#);
    super::super::set_place_solver(&mut engine.state.borrow_mut(), 2);
    run(&vm, &engine, r#"shared.counted(true, "switched back")"#);
}

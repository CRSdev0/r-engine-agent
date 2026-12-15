use glam::Vec3;
use super::super::{body::Bodies, rows::Schedule, sleep::Sleep};

const START_TICKS: usize = 120;
const GLIDE: f32 = 0.321;
const BALL_RIM: f32 = 0.263;
const ACCELERATION: f32 = 0.24;

#[derive(Clone, Copy, Default)]
struct History {
    root: Option<crate::InstanceId>,
    next_tick: Option<usize>,
    admitted_at: usize,
    next_check: usize,
    drift: Vec3,
    turn: Vec3,
    linear_change: Vec3,
    spin_change: Vec3,
    support_moved: bool,
}

#[derive(Default)]
pub(in super::super) struct SleepChecks {
    bodies: Vec<History>,
    /// The bodies the last `finish` froze on a check tick of an earlier frame than its own.
    late: Vec<super::super::body::BodyId>,
}

impl SleepChecks {
    /// Studio 0.749 probe-core-o/sleep-map, both takes: a box whose anchored platform is CFramed every frame stays
    /// awake through every check and sleeps on its next check once the platform stops. The move holds only the check
    /// of the frame it was written before; the body's age and history carry on.
    pub fn hold_moved_support(&mut self, id: super::super::body::BodyId) {
        if self.bodies.len() <= id { self.bodies.resize(id + 1, History::default()); }
        self.bodies[id].support_moved = true;
    }

    /// Whether the last `finish` froze `id` on a check tick that fell before its frame's first tick (the check's
    /// deadline passed during the previous frame's step), which GetNumAwakeParts reads (physics/mod.rs `awake_check_tick`).
    pub fn froze_late(&self, id: super::super::body::BodyId) -> bool { self.late.contains(&id) }

    pub fn finish(&mut self, sleep: &mut Sleep, bodies: &mut Bodies, frame: Schedule, gravity: f32) -> bool {
        if self.bodies.len() < bodies.meta.len() { self.bodies.resize(bodies.meta.len(), History::default()); }
        self.late.clear();
        let mut changed = false;
        for index in 0..bodies.awake.len() {
            let id = bodies.awake[index];
            let m = &bodies.meta[id];
            let history = &mut self.bodies[id];
            if m.first || m.held || history.root != Some(m.root) || history.next_tick != Some(frame.first) {
                *history = History { admitted_at: frame.first, ..History::default() };
            }
            let support_moved = std::mem::take(&mut history.support_moved);
            if m.held || m.humanoid || m.driven_awake { continue; }
            history.root = Some(m.root);
            history.next_tick = Some(frame.first.wrapping_add(frame.count));
            let clock = m.clock();
            let Some((last_tick, last_stride)) = (0..frame.count).rev().find_map(|offset| {
                let tick = frame.first.wrapping_add(offset);
                clock.starting(tick).map(|stride| (tick, stride))
            }) else { continue; };
            let intervals = clock.intervals(frame.first, frame.count);
            let ticks: usize = intervals.into_iter().map(|(stride, count)| stride * count).sum();
            let starts: usize = intervals.into_iter().map(|(_, count)| count).sum();
            // In s06/stack10 the coarse gravity impulse on frame 8 overlaps three new fine
            // starts. They all update motion history, while the world clock advances four ticks.
            let last_start = last_tick.wrapping_sub(history.admitted_at);
            let dt = ticks as f32 / 240.0;
            let multiplier = (ticks as f32) * 0.25;
            // Studio 0.749, solver-probes/stack-sleep: the 100:1 box sleeps with 0.661 stud/s
            // retained velocity. Motion comes from the corrected pose. Physical acceleration
            // comes from velocity change: the 0.3924 stud/s² glide stays awake until it stops.
            // In no-collision-resting-pair an awake box kicked at 240 Hz sleeps 14 frames
            // later. The same impact history decays more slowly on the 60 Hz clock.
            let motion_weight = if starts == 1 { 0.30 } else { 1.0 - 0.70_f32.powi(starts as i32) };
            let turn_weight = if ticks == 4 { 0.125 } else { 1.0 - 0.875_f32.powf(multiplier) };
            let displacement = (bodies.pos[id] - m.start) / dt;
            let rotation = bodies.rot[id] * m.start_rot.conjugate();
            let turn = if rotation.w < 0.0 { -rotation } else { rotation };
            let turn = Vec3::new(turn.x, turn.y, turn.z) * (2.0 / dt);
            let before = [history.drift, history.turn, history.linear_change, history.spin_change];
            history.drift = history.drift.lerp(displacement, motion_weight);
            history.turn = history.turn.lerp(turn, turn_weight);
            // The 100:1 box takes three fine starts and one coarse start at birth.
            // Filtering velocity changes gives 0.161 stud/s² at its PH30 check. Filtering
            // acceleration before the rate change gives 0.410 and misses its sleep.
            let linear_change = bodies.velocity.linear[id] - m.last_linear;
            let spin_change = bodies.velocity.spin[id] - m.last_spin;
            for (stride, count) in intervals {
                if count == 0 { continue; }
                let fraction = stride as f32 / ticks as f32;
                let weight = if count == 1 { 0.10 } else { 1.0 - 0.90_f32.powi(count as i32) };
                history.linear_change = history.linear_change.lerp(linear_change * fraction, weight);
                history.spin_change = history.spin_change.lerp(spin_change * fraction, weight);
            }
            // The phase-zero impulse integrates its 31st step at age 120. A body can take
            // seven fine ticks in one callback at birth or when its write hold ends.
            let deadline = history.next_check.max(START_TICKS - 1);
            if last_start < deadline { continue; }
            // Studio 0.749 material-pairs/sample-slide-a..d (r0): all 24 sliding boxes sleep on the first frame their filters
            // pass, odd or even. finish() runs once per 4-tick frame, so the 2-step period of strides 1 and 2 (at most 4
            // ticks) already checks every frame; stride 4 goes from every other frame to every frame. A body a constraint row
            // ties to another part, anchored or not (`RateLink::Source`), keeps every other frame:
            // constraint-props/prismatic-limit-restitution's block on its rail passes the filters on f116 and Studio sleeps it
            // on f122. A mover's row on the body alone (`IndependentDrive`) doesn't count: mover-props/bodyposition-reached-target's
            // box sleeps on f124 as in Studio, not f125. Welds and other rigid joints build one assembly and write no rows.
            // That is one sample per side for constraints: the other constrained sleepers on the board (hinge and prismatic
            // limit restitution, rope restitution, measure-contact/sleep-joints) freeze on the same frame under either period.
            let tied = m.rate_link == super::super::rate::RateLink::Source;
            // Studio 0.749 events/sleep-entry-release (13 zero-gravity balls pushed out of a wall from release frames 11 to 29,
            // residues 0 to 3): such a ball checks every other frame on this deadline's grid, so it freezes on even frames at
            // residue 1 and odd ones at 0, 2 and 3. Where the check tick falls inside the previous frame's step (residues 0, 2
            // and 3, `last_start` past the deadline by 1 to 3 ticks), the history from before this frame's update has to pass
            // as well: a ball whose filters first pass on an odd frame there freezes two frames later, as in Studio. The
            // current history still has to pass: events/filter-sleep-property's CollisionGroup write on such a frame pushes
            // the ball out from then on. limits/overlap-tolerance and events/filter-sleep-registry match with it too.
            // A ball in zero gravity stands in for whatever feature Studio keys on; it is not a claim that Studio reads the
            // shape. Every measured case is a zero-gravity ball, while material-pairs/sample-slide-a..d's boxes under gravity
            // need the every-frame check above. Zero gravity alone moves the same board rows; a capture with zero-gravity
            // blocks and with balls resting under gravity will decide the scope. R_ENGINE_NEXTGEN_SLEEP_GRID=0 turns it off.
            let grid = sleep_grid() && gravity == 0.0 && matches!(m.flight_shape, super::super::FlightShape::Ball);
            let period = if last_stride >= 4 && !tied && !grid { last_stride } else { 2 * last_stride };
            let late_tick = grid && last_start > deadline;
            history.next_check = last_start.saturating_add(period - (last_start - deadline) % period);
            // Studio 0.749: the side-2 cube and diameter-2 ball both sleep at 0.263 rad/s.
            // A cube's stored radius reaches its corner; its measured spin limit scales
            // with half its side. The side-1 and side-4 controls distinguish the two radii.
            let turn_limit_sq = match m.flight_shape {
                super::super::FlightShape::Ball => BALL_RIM * BALL_RIM,
                super::super::FlightShape::Cube { .. } => 3.0 * BALL_RIM * BALL_RIM,
                _ => 0.42 * 0.42,
            };
            let change_limit = ACCELERATION * (last_stride as f32 / 240.0);
            // A support removed on PH56 leaves a frozen body with a final free step at
            // -0.4004 stud/s under gravity 24. The preceding impact and gravity enter the
            // same signed history, even on a step without a contact.
            // Studio 0.749 bounce/first-impact-and-rest, residue 1: Ball2 keeps falling from the top
            // of its second bounce, where the rebound and gravity's −g·h cancel in that signed
            // history on the same check as its drift. Every body Studio put to sleep without a
            // contact or constraint was in zero gravity (spinning cubes, impulse glides, the
            // 32-stud gap box), and sleep/remove-support's box falls once its floor moves away.
            let free_fall = gravity != 0.0 && !m.contact && !m.constrained;
            let settled = |[drift, turn, linear_change, spin_change]: [Vec3; 4]| drift.length_squared() <= GLIDE * GLIDE
                && turn.length_squared() * m.radius.powi(2) <= turn_limit_sq
                && linear_change.length_squared() <= change_limit * change_limit
                && spin_change.length_squared() * m.radius.powi(2) <= change_limit * change_limit;
            if !free_fall && !support_moved && settled([history.drift, history.turn, history.linear_change, history.spin_change])
                && (!late_tick || settled(before)) {
                if history.admitted_at.wrapping_add(deadline) < frame.first { self.late.push(id); }
                sleep.sleep_assembly(bodies, id);
                *history = History::default();
                changed = true;
            }
        }
        changed
    }
}

/// The every-other-frame check of a zero-gravity ball (`finish`). `R_ENGINE_NEXTGEN_SLEEP_GRID=0` turns it off.
fn sleep_grid() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_SLEEP_GRID, &ON, |v| v.is_none_or(|v| v != "0"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Engine, InstanceId, Options, PhysicsSolver, RunContext, lua, scheduler, world::{gravity::Body, tests::run}};
    use glam::Mat3;

    fn test_world(phase: u8) -> (mlua::Lua, std::rc::Rc<Engine>) {
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        lua::start(&vm, &engine).unwrap();
        super::super::super::set_test_clock(&engine, Some(phase), None);
        (vm, engine)
    }

    #[test]
    fn nextgen_sleep_keeps_the_loaded_box_velocity_after_the_mixed_birth_step() {
        let (vm, engine) = test_world(1);
        run(&vm, &engine, r#"
            for i, density in {1, 1, 100} do
                local p = Instance.new("Part")
                p.Name = ({"Floor", "Lower", "Upper"})[i]
                p.Size = if i == 1 then Vector3.new(8, 2, 8) else Vector3.one * 2
                p.Position = Vector3.new(0, 2 * i - 3, 0)
                p.Anchored = i == 1
                p.CustomPhysicalProperties = PhysicalProperties.new(density, 0.5, 0, 1, 1)
                p.Parent = workspace
            end
        "#);
        for _ in 0..30 { scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        run(&vm, &engine, r#"
            local p = workspace.Upper
            assert(math.abs(p.AssemblyLinearVelocity.Y + 0.6612) < 0.001)
            p:SetAttribute("Rest", p.CFrame)
        "#);
        scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        // Frozen on frame 30; GetNumAwakeParts drops a frame after the freeze, as Studio's does.
        run(&vm, &engine, "assert(workspace.Upper.CFrame == workspace.Upper:GetAttribute('Rest')) assert(workspace:GetNumAwakeParts() == 0)");
    }

    #[test]
    fn nextgen_sleep_resize_updates_mass_and_keeps_the_resting_body_asleep() {
        let (vm, engine) = test_world(0);
        run(&vm, &engine, r#"
            local floor = Instance.new("Part")
            floor.Anchored, floor.Size, floor.Position, floor.Parent = true, Vector3.new(48,2,48), Vector3.new(0,-1,0), workspace
            for i, name in {"Grow","Shrink"} do
                local p = Instance.new("Part")
                p.Name, p.Size, p.Position, p.Parent = name, Vector3.new(2,2,2), Vector3.new(0,1,i*8), workspace
            end
        "#);
        for _ in 1..70 { scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        run(&vm, &engine, r#"
            assert(workspace:GetNumAwakeParts() == 0, "both boxes should be asleep before the size write")
            for _, p in {workspace.Grow,workspace.Shrink} do
                p:SetAttribute("Rest",p.CFrame)
                p:SetAttribute("Velocity",p.AssemblyLinearVelocity)
                p:SetAttribute("OldMass",p.AssemblyMass)
                p.Size = Vector3.new(2, if p.Name == "Grow" then 4 else 1, 2)
            end
        "#);
        for _ in 70..=90 { scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        run(&vm, &engine, r#"
            assert(workspace:GetNumAwakeParts() == 0, "a size-only edit woke a box")
            for _, p in {workspace.Grow,workspace.Shrink} do
                assert(p.CFrame == p:GetAttribute("Rest"), p.Name .. " moved after its size edit")
                assert(p.AssemblyLinearVelocity == p:GetAttribute("Velocity"), p.Name .. " lost its retained velocity")
                assert(p.AssemblyMass ~= p:GetAttribute("OldMass"), p.Name .. " kept its old mass")
            end
            workspace.Shrink:ApplyImpulse(Vector3.new(8,0,0))
            local p = workspace.Grow
            p.Position += Vector3.new(0,10,0)
            p.Size = Vector3.new(2,2,2)
        "#);
        scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        run(&vm, &engine, r#"
            assert(workspace.Shrink.Position.X > 0, "the impulse did not move the smaller box")
            assert(workspace.Grow.AssemblyLinearVelocity.Y < -1, "the resized, repositioned box did not fall")
            assert(workspace:GetNumAwakeParts() == 2, "both boxes should be awake after the edits")
        "#);
    }

    #[test]
    fn nextgen_sleep_releases_both_loads_when_their_mobile_support_withdraws() {
        let (vm, engine) = test_world(0);
        run(&vm, &engine, r#"
            local function part(name, size, pos, anchored)
                local p = Instance.new("Part")
                p.Name, p.Size, p.Position, p.Anchored = name, size, pos, anchored
                p.CustomPhysicalProperties = PhysicalProperties.new(1,0,0,1,1)
                p.Parent = workspace
            end
            part("Floor", Vector3.new(128,2,64), Vector3.new(0,-1,0), true)
            for i, name in {"Base", "LowerLoad", "UpperLoad"} do
                part(name, Vector3.one * 2, Vector3.new(0,2*i-1,0), false)
            end
            part("Control", Vector3.one * 2, Vector3.new(0,1,16), false)
        "#);
        for _ in 0..80 { scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        run(&vm, &engine, r#"
            assert(workspace:GetNumAwakeParts() == 0, "the stack must be asleep before the impulse")
            for _, p in {workspace.LowerLoad, workspace.UpperLoad, workspace.Control} do
                p:SetAttribute("Rest", p.CFrame)
            end
            local base = workspace.Base
            base:ApplyImpulse(Vector3.new(8 * base.AssemblyMass, 0, 0))
        "#);
        for _ in 0..6 { scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        run(&vm, &engine, r#"
            assert(workspace.Base.Position.X > 0 and workspace.Base.Position.X < 2)
            assert(workspace.LowerLoad.CFrame == workspace.LowerLoad:GetAttribute("Rest"))
            assert(workspace.UpperLoad.CFrame == workspace.UpperLoad:GetAttribute("Rest"))
        "#);
        for _ in 0..44 { scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        run(&vm, &engine, r#"
            assert(workspace.Base.Position.X > 4)
            assert(workspace.LowerLoad.Position.Y < 1.1, "the lower load stayed suspended")
            assert(workspace.UpperLoad.Position.Y < 3.2, "the upper load stayed suspended")
            assert(workspace.Control.CFrame == workspace.Control:GetAttribute("Rest"))
        "#);
    }

    /// The fo-probe/wake-* rig: a 12x1x4 plate on an anchored ledge, overhanging it by 3, with a 2-stud box and a second
    /// box on top asleep on the overhang, all frictionless. A striker of mass 100 rests 0.02 right of the plate. Returns
    /// that `awake` parts are awake one frame after `trigger`.
    fn assert_awake_after_a_push_on_the_sleeping_plate(trigger: &str, awake: usize, who: &str) {
        let (vm, engine) = test_world(0);
        run(&vm, &engine, r#"
            local function part(name, size, pos, anchored, density)
                local p = Instance.new("Part")
                p.Name, p.Size, p.Position, p.Anchored = name, size, pos, anchored
                p.CustomPhysicalProperties = PhysicalProperties.new(density or 1, 0, 0, 1, 1)
                p.Parent = workspace
            end
            part("Ledge", Vector3.new(30, 4, 6), Vector3.new(15, -2, 0), true)
            part("Plate", Vector3.new(12, 1, 4), Vector3.new(3, 0.5, 0), false)
            part("Box", Vector3.one * 2, Vector3.new(-2, 2, 0), false)
            part("Top", Vector3.one * 2, Vector3.new(-2, 4, 0), false)
            part("Striker", Vector3.new(1, 1, 4), Vector3.new(9.52, 0.5, 0), true, 25)
        "#);
        for _ in 0..80 { scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        run(&vm, &engine, &format!(r#"
            assert(workspace:GetNumAwakeParts() == 0, "the rig must be asleep before the push")
            local striker, plate = workspace.Striker, workspace.Plate
            {trigger}
        "#));
        scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        run(&vm, &engine, &format!(r#"
            local awake = workspace:GetNumAwakeParts()
            assert(awake == {awake}, "{who} should be awake, not " .. awake .. " parts")
        "#));
    }

    #[test]
    fn nextgen_sleep_an_impact_wakes_the_loads_asleep_on_the_struck_body() {
        // Studio 0.749 fo-probe/wake-hard and wake-stack, residues 0-3: the striker freed at 10 stud/s wakes the plate,
        // the box and the top box in the strike frame. fo-probe/wake-gentle: at 0.5 stud/s it stops against the sleeping
        // plate, which stays asleep with its loads. fo-probe/hold-slide: a velocity write wakes the plate alone.
        let strike = "striker.Anchored = false; striker.AssemblyLinearVelocity = Vector3.new(-10, 0, 0)";
        assert_awake_after_a_push_on_the_sleeping_plate(strike, 4, "the striker, plate, box and top box");
        let gentle = "striker.Anchored = false; striker.AssemblyLinearVelocity = Vector3.new(-0.5, 0, 0)";
        assert_awake_after_a_push_on_the_sleeping_plate(gentle, 1, "the striker alone");
        assert_awake_after_a_push_on_the_sleeping_plate("plate.AssemblyLinearVelocity = Vector3.new(-10, 0, 0)", 1,
            "the written plate alone");
    }

    /// Checks the first frame anything but the striker is awake, after `trigger` runs on the sleeping row of
    /// scratch/cellwake lane A: target T in x-cell 1, sleepers L0 (cell 0), LS (0|1), M1 (1, a stud from T), RS (1|2), R2 (2).
    fn assert_first_wake_of_the_sleeping_row(trigger: &str, awake: usize, who: &str) {
        let (vm, engine) = test_world(0);
        run(&vm, &engine, r#"
            local function part(name, pos, anchored)
                local p = Instance.new("Part")
                p.Name, p.Size, p.Position, p.Anchored = name, Vector3.one * 2, pos, anchored
                p.Parent = workspace
                return p
            end
            local floor = part("Floor", Vector3.new(10, -1, 6), true)
            floor.Size = Vector3.new(60, 2, 40)
            for name, x in {T = 10, L0 = 4.2, LS = 7.3, M1 = 13.5, RS = 16.4, R2 = 20} do part(name, Vector3.new(x, 1, 6), false) end
            part("Striker", Vector3.new(10, 1, 3.5), true)
        "#);
        for _ in 0..80 { scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        run(&vm, &engine, &format!(r#"
            assert(workspace:GetNumAwakeParts() == 0, "the row must be asleep before the trigger")
            local striker, target = workspace.Striker, workspace.T
            {trigger}
        "#));
        for _ in 0..20 {
            scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            run(&vm, &engine, &format!(r#"
                local awake = workspace:GetNumAwakeParts() - (if workspace.Striker.Anchored then 0 else 1)
                if awake > 0 and not workspace:GetAttribute("Woke") then
                    workspace:SetAttribute("Woke", true)
                    assert(awake == {awake}, "{who} should wake first, not " .. awake .. " parts")
                end
            "#));
        }
        run(&vm, &engine, r#"assert(workspace:GetAttribute("Woke"), "nothing woke")"#);
    }

    #[test]
    fn nextgen_sleep_an_impact_wakes_the_sleepers_in_the_struck_bodys_contact_cell() {
        // Studio 0.749 scratch/cellwake lane A, residues 0 and 3: a 10 stud/s strike on T wakes T, M1 (not touching)
        // and the straddlers LS and RS in the strike frame. L0 and R2 share no cell with T and stay asleep, so the
        // straddlers don't pass the wake on. A velocity write on T wakes T alone.
        let strike = "striker.Anchored = false; striker.AssemblyLinearVelocity = Vector3.new(0, 0, 10)";
        assert_first_wake_of_the_sleeping_row(strike, 4, "T, LS, M1 and RS");
        assert_first_wake_of_the_sleeping_row("target.AssemblyLinearVelocity = Vector3.new(0, 0, 10)", 1, "the written T alone");
    }

    #[test]
    fn nextgen_sleep_a_struck_bodys_support_carries_the_wake_into_its_own_cells() {
        // Studio 0.749 scratch/cellwake2 lane N, residues 0 and 3: a 10 stud/s projectile strikes T, asleep on the plank
        // Pk (x-cells 1 and 2), and wakes T, Pk and Z (x-cell 2, shares a cell with Pk only) in the strike frame. Z3
        // (x-cell 3) stays asleep. With cells alone Pk would wake as T's cell-mate but not pass the wake on to Z.
        let (vm, engine) = test_world(0);
        run(&vm, &engine, r#"
            local SLEEPER, GROUND = PhysicalProperties.new(1, 0.5, 0, 1, 1), PhysicalProperties.new(1, 0.5, 0, 0.01, 1)
            local function part(name, size, pos, anchored, props)
                local p = Instance.new("Part")
                p.Name, p.Size, p.Position, p.Anchored = name, size, pos, anchored
                p.CustomPhysicalProperties = props or SLEEPER
                p.Parent = workspace
                return p
            end
            part("Floor", Vector3.new(120, 2, 160), Vector3.new(20, -1, 60), true, GROUND)
            part("Shelf", Vector3.new(2, 0.5, 4.3), Vector3.new(11, 1, 94.15), true, GROUND)
            part("Pk", Vector3.new(8, 1, 2), Vector3.new(13, 0.5, 97.5), false)
            part("T", Vector3.one * 2, Vector3.new(11, 2, 97.5), false)
            part("Z", Vector3.one * 2, Vector3.new(21, 1, 97.5), false)
            part("Z3", Vector3.one * 2, Vector3.new(28, 1, 97.5), false)
        "#);
        for _ in 0..80 { scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        run(&vm, &engine, r#"
            assert(workspace:GetNumAwakeParts() == 0, "the lane must be asleep before the strike")
            local p = Instance.new("Part")
            p.Name, p.Size, p.Position = "Pj", Vector3.one, Vector3.new(11, 1.75, 94.5)
            p.CustomPhysicalProperties = PhysicalProperties.new(1, 0, 0, 100, 1)
            p.Parent = workspace
            p.AssemblyLinearVelocity = Vector3.new(0, 0, 10)
        "#);
        for _ in 0..20 {
            scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            run(&vm, &engine, r#"
                local awake = workspace:GetNumAwakeParts() - 1
                if awake > 0 and not workspace:GetAttribute("Woke") then
                    workspace:SetAttribute("Woke", true)
                    assert(awake == 3, "T, Pk and Z should wake first, not " .. awake .. " parts")
                end
            "#);
        }
        run(&vm, &engine, r#"assert(workspace:GetAttribute("Woke"), "nothing woke")"#);
    }

    #[test]
    fn nextgen_sleep_a_layer_settling_onto_a_sleeping_one_closes_at_their_relative_speed() {
        // Studio 0.749 scratch/tower30-all, residues 1 and 2, two takes each: the tower sleeps from the floor up, and each
        // awake layer settles onto the sleeping one below it while reporting 1.07-2.39 stud/s down (the sleeper keeps its
        // own reported velocity, 0.2-0.3 stud/s less), without waking it. No layer wakes before f115 at any residue.
        let (vm, engine) = test_world(1);
        run(&vm, &engine, r#"
            local floor = Instance.new("Part")
            floor.Size, floor.Position, floor.Anchored = Vector3.new(180, 2, 180), Vector3.new(0, -1, 0), true
            floor.Parent = workspace
            for level = 1, 30 do
                local p = Instance.new("Part")
                p.Name, p.Size, p.Material = "Layer" .. level, Vector3.new(6, 1, 6), Enum.Material.Wood
                p.Position = Vector3.new(0, level - 0.5 + 0.015 * level, 0)
                p.Parent = workspace
            end
            workspace:SetAttribute("Fewest", 30)
        "#);
        for frame in 1..=110 {
            scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            run(&vm, &engine, &format!(r#"
                local awake = workspace:GetNumAwakeParts()
                assert(awake <= workspace:GetAttribute("Fewest"), "a sleeping layer woke at f{frame}: " .. awake .. " awake")
                workspace:SetAttribute("Fewest", awake)
            "#));
        }
        run(&vm, &engine, r#"assert(workspace:GetNumAwakeParts() <= 24, "the lower layers should be asleep by f110")"#);
    }

    #[test]
    fn nextgen_sleep_ages_the_ten_box_stack_on_world_starts_after_contact_promotion() {
        let (vm, engine) = test_world(0);
        run(&vm, &engine, r#"
            local floor = Instance.new("Part")
            floor.Anchored, floor.Size, floor.Position, floor.Parent = true, Vector3.new(200,2,200), Vector3.new(0,-1,0), workspace
            for i = 1, 10 do
                local box = Instance.new("Part")
                box.Name, box.Size, box.Position = "S"..i, Vector3.one*2, Vector3.yAxis*(2*i-1)
                box.CustomPhysicalProperties = PhysicalProperties.new(1,.5,0,1,1)
                box.Parent = workspace
            end
        "#);
        for frame in 1..=32 {
            let ticks = match frame { 10 => 3, 11 => 5, _ => 4 };
            scheduler::step(&vm, &engine, Some(ticks as f64 / 240.0)).unwrap();
            if frame == 30 {
                run(&vm, &engine, r#"
                    for _, p in {workspace.S1,workspace.S2} do p:SetAttribute("Before",p.CFrame) end
                "#);
            } else if frame == 31 {
                run(&vm, &engine, r#"
                    for _, p in {workspace.S1,workspace.S2} do
                        assert(p.CFrame ~= p:GetAttribute("Before"), p.Name .. " slept before its frame-31 start")
                        p:SetAttribute("Rest",p.CFrame)
                    end
                "#);
            } else if frame == 32 {
                run(&vm, &engine, r#"
                    for _, p in {workspace.S1,workspace.S2} do assert(p.CFrame == p:GetAttribute("Rest")) end
                "#);
            }
        }
    }

    #[test]
    fn nextgen_sleep_spinning_cubes_use_their_half_side() {
        let (vm, engine) = test_world(0);
        run(&vm, &engine, r#"
            workspace.Gravity = 0
            for i, arm in {{1,.5}, {2,.27}, {2,.3}, {4,.15}} do
                local p = Instance.new("Part")
                p.Name, p.Size, p.Position = "Spin"..i, Vector3.one*arm[1], Vector3.zAxis*(16*i)
                p.CanCollide, p.Parent = false, workspace
                p.AssemblyAngularVelocity = Vector3.xAxis*arm[2]
            end
        "#);
        for _ in 0..31 { scheduler::step(&vm, &engine, Some(1.0/60.0)).unwrap(); }
        run(&vm, &engine, r#"
            for i=1,4 do
                local p = workspace["Spin"..i]
                p:SetAttribute("Rest",p.CFrame)
                p:SetAttribute("Omega",p.AssemblyAngularVelocity)
            end
        "#);
        for _ in 31..144 { scheduler::step(&vm, &engine, Some(1.0/60.0)).unwrap(); }
        run(&vm, &engine, r#"
            for i=1,4 do
                local p = workspace["Spin"..i]
                assert((p.CFrame == p:GetAttribute("Rest")) == (i <= 2),p.Name)
                if i <= 2 then assert(p.AssemblyAngularVelocity == p:GetAttribute("Omega")) end
            end
        "#);
    }

    #[test]
    fn nextgen_sleep_moved_support_gets_one_old_start_while_bounds_share_a_cell() {
        let (vm, engine) = test_world(0);
        run(&vm, &engine, r#"
            for i, x in {4.25,6.25,8.25,0,0,.5,0,0} do
                local floor=Instance.new("Part")
                floor.Name, floor.Size = "F"..i, Vector3.new(4,2,8)
                floor.Anchored, floor.Position, floor.Parent = true, Vector3.new(x,-1,16*i), workspace
                local p=Instance.new("Part")
                p.Name, p.Size, p.Position, p.Parent = "B"..i, Vector3.one*2, Vector3.new(x,1,16*i), workspace
            end
        "#);
        for _ in 0..70 { scheduler::step(&vm,&engine,Some(1.0/60.0)).unwrap(); }
        run(&vm,&engine,r#"
            assert(workspace:GetNumAwakeParts()==0)
            for i=1,3 do workspace["F"..i].Position += Vector3.xAxis*5 end
            workspace.F4.Position -= Vector3.yAxis*.4
            workspace.F5:Destroy()
            workspace.F6.Position += Vector3.xAxis*9.8
            workspace.F7.Position += Vector3.xAxis*10.294
            workspace.F8.Position += Vector3.xAxis*10.302
        "#);
        scheduler::step(&vm,&engine,Some(1.0/60.0)).unwrap();
        run(&vm,&engine,r#"
            for i=1,8 do
                local p=workspace["B"..i]
                local expected=if i==2 or i==5 or i==8 then -3.27327347 else -.00327325
                assert(math.abs(p.AssemblyLinearVelocity.Y-expected)<.00001,p.Name..": "..p.AssemblyLinearVelocity.Y)
            end
        "#);
        scheduler::step(&vm,&engine,Some(1.0/60.0)).unwrap();
        run(&vm,&engine,r#"
            for _,p in {workspace.B1,workspace.B3,workspace.B4,workspace.B6,workspace.B7} do
                assert(math.abs(p.AssemblyLinearVelocity.Y+3.27327347)<.00001,p.Name)
            end
        "#);
    }

    // Studio 0.749 wake-triggers/moved-load, phase 0: a sleeping box lifted by a pose write takes its first step on its old
    // contact, keeping its resting velocity reading (−0.0032732 on the floor, −0.0130930 on a sleeping box), then falls a
    // full step; the sleeping support under the lifted box stays asleep.
    #[test]
    fn nextgen_sleep_a_lifted_sleeping_load_steps_once_on_its_old_support() {
        let (vm, engine) = test_world(0);
        run(&vm, &engine, r#"
            local floor = Instance.new("Part")
            floor.Name, floor.Size, floor.Anchored = "Floor", Vector3.new(40, 2, 10), true
            floor.Position, floor.Parent = Vector3.new(0, -1, 0), workspace
            for _, spec in {{"Lifted", 0, 1}, {"Support", 10, 1}, {"Load", 10, 3}} do
                local p = Instance.new("Part")
                p.Name, p.Size, p.Position, p.Parent = spec[1], Vector3.one * 2, Vector3.new(spec[2], spec[3], 0), workspace
            end
        "#);
        for _ in 0..90 { scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        run(&vm, &engine, r#"
            assert(workspace:GetNumAwakeParts() == 0)
            workspace:SetAttribute("Rest", workspace.Support.CFrame)
            for _, p in {workspace.Lifted, workspace.Load} do
                workspace:SetAttribute(p.Name, p.AssemblyLinearVelocity.Y)
                p.CFrame += Vector3.yAxis * 0.5
            end
            assert(math.abs(workspace:GetAttribute("Lifted") + 0.00327325) < 0.00001)
        "#);
        scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        run(&vm, &engine, r#"
            for _, p in {workspace.Lifted, workspace.Load} do
                local vy = p.AssemblyLinearVelocity.Y
                assert(math.abs(vy - workspace:GetAttribute(p.Name)) < 0.00001, p.Name .. ": " .. vy)
            end
            assert(workspace.Support.CFrame == workspace:GetAttribute("Rest"))
        "#);
        scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        run(&vm, &engine, r#"
            local vy = workspace.Lifted.AssemblyLinearVelocity.Y
            assert(math.abs(vy + 3.27327347) < 0.00001, "Lifted: " .. vy)
            assert(workspace.Load.AssemblyLinearVelocity.Y < -3.27, "Load")
            assert(workspace.Support.CFrame == workspace:GetAttribute("Rest"))
        "#);
    }

    // A sleeping support that a striker wakes in the write frame doesn't keep the lifted load's old contact: the load falls
    // freely on its first step (−3.2831, as with the rule off; with the old contact kept it reads −0.0131). The striker is
    // launched a frame earlier, so its impact wake reads last frame's velocity; its contact with the support starts a
    // frame later, so the struck support hasn't moved yet.
    #[test]
    fn nextgen_sleep_a_lifted_load_drops_its_old_contact_when_its_support_is_struck() {
        let (vm, engine) = test_world(0);
        run(&vm, &engine, r#"
            local floor = Instance.new("Part")
            floor.Name, floor.Size, floor.Anchored = "Floor", Vector3.new(40, 2, 10), true
            floor.Position, floor.Parent = Vector3.new(0, -1, 0), workspace
            for _, spec in {{"Support", 10, 1}, {"Load", 10, 3}, {"Striker", 12.6, 1}} do
                local p = Instance.new("Part")
                p.Name, p.Size, p.Position, p.Parent = spec[1], Vector3.one * 2, Vector3.new(spec[2], spec[3], 0), workspace
            end
        "#);
        for _ in 0..90 { scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
        run(&vm, &engine, r#"
            assert(workspace:GetNumAwakeParts() == 0)
            workspace.Striker.AssemblyLinearVelocity = Vector3.new(-30, 0, 0)
        "#);
        scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        run(&vm, &engine, r#"
            assert(workspace:GetNumAwakeParts() == 1, "only the striker is awake before the write")
            workspace.Load.CFrame += Vector3.yAxis * 0.5
        "#);
        scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
        run(&vm, &engine, r#"
            local awake = workspace:GetNumAwakeParts()
            assert(awake == 3, "the strike didn't wake the support in the write frame: " .. awake .. " awake")
            local vy = workspace.Load.AssemblyLinearVelocity.Y
            assert(vy < -3, "Load kept its old contact: " .. vy)
        "#);
    }

    #[test]
    fn nextgen_sleep_wakes_on_the_first_and_last_touch_listener() {
        let (vm, engine) = test_world(1);
        run(&vm, &engine, r#"
            workspace.Gravity = 24
            for i, name in {"First", "Last", "Extra", "Read"} do
                local floor = Instance.new("Part")
                floor.Name, floor.Size = name.."Floor", Vector3.new(12,2,12)
                floor.Anchored, floor.Position, floor.Parent = true, Vector3.new(0,100,24*i), workspace
                local ball = Instance.new("Part")
                ball.Name, ball.Size, ball.Shape = name, Vector3.one*2, Enum.PartType.Ball
                ball.CustomPhysicalProperties = PhysicalProperties.new(1,.5,0)
                ball.Position, ball.Parent = Vector3.new(0,101.98,24*i), workspace
                ball.Touched:Connect(function() end)
                if name == "Last" then _G.lastFloorListener = floor.Touched:Connect(function() end) end
                if name == "Extra" then floor.Touched:Connect(function() end) end
            end
        "#);
        for _ in 1..48 { scheduler::step(&vm, &engine, Some(1.0/60.0)).unwrap(); }
        run(&vm, &engine, r#"
            assert(workspace:GetNumAwakeParts() == 0)
            workspace.FirstFloor.TouchEnded:Connect(function() end)
            _G.lastFloorListener:Disconnect()
            workspace.ExtraFloor.TouchEnded:Connect(function() end)
            workspace.Read:GetTouchingParts()
        "#);
        scheduler::step(&vm, &engine, Some(1.0/60.0)).unwrap();
        run(&vm, &engine, r#"
            assert(workspace:GetNumAwakeParts() == 2)
            for _, p in {workspace.First, workspace.Last} do
                assert(math.abs(p.AssemblyLinearVelocity.Y + .00009992) < .000001, p.Name)
            end
            for _, p in {workspace.Extra, workspace.Read} do
                assert(math.abs(p.AssemblyLinearVelocity.Y + .000400394) < .000001, p.Name)
            end
        "#);
        for _ in 49..68 { scheduler::step(&vm, &engine, Some(1.0/60.0)).unwrap(); }
        run(&vm, &engine, "workspace.FirstFloor.Position += Vector3.xAxis*32");
        scheduler::step(&vm, &engine, Some(1.0/60.0)).unwrap();
        run(&vm, &engine, "assert(math.abs(workspace.First.AssemblyLinearVelocity.Y + .40040043) < .000001)");
    }

    #[test]
    fn nextgen_sleep_touch_listener_requires_a_penetrating_solid_contact() {
        let (vm, engine) = test_world(0);
        run(&vm, &engine, r#"
            workspace.Gravity = 0
            for i, gap in {-.01, 0, .001, -.01, 32} do
                local floor = Instance.new("Part")
                floor.Name, floor.Size = "Floor"..i, Vector3.new(12,2,12)
                floor.Anchored, floor.CanCollide = true, i ~= 4
                floor.Position, floor.Parent = Vector3.new(0,100,24*i), workspace
                local box = Instance.new("Part")
                box.Name, box.Size = "Box"..i, Vector3.one*2
                box.Position, box.Parent = Vector3.new(0,102+gap,24*i), workspace
                box.AssemblyLinearVelocity = Vector3.xAxis*.18
            end
        "#);
        for _ in 0..60 { scheduler::step(&vm, &engine, Some(1.0/60.0)).unwrap(); }
        run(&vm, &engine, r#"
            assert(workspace:GetNumAwakeParts() == 0)
            for i=1,5 do
                local box = workspace["Box"..i]
                box:SetAttribute("Rest",box.CFrame)
                local part = if i == 5 then box else workspace["Floor"..i]
                part.Touched:Connect(function() end)
            end
        "#);
        scheduler::step(&vm, &engine, Some(1.0/60.0)).unwrap();
        run(&vm, &engine, r#"
            assert(workspace:GetNumAwakeParts() == 1)
            for i=1,5 do
                local box = workspace["Box"..i]
                assert((box.CFrame ~= box:GetAttribute("Rest")) == (i == 1), box.Name)
            end
        "#);
    }

    #[test]
    fn nextgen_sleep_after_an_impulse_keeps_the_phase_zero_final_pose() {
        let (vm, engine) = test_world(0);
        run(&vm, &engine, r#"
            workspace.Gravity = 0
            for i, name in {"Below", "Above"} do
                local p = Instance.new("Part")
                p.Name, p.Size, p.Position, p.CanCollide = name, Vector3.new(2, 2, 2), Vector3.new(0, 60, i * 8), false
                p.Parent = workspace
            end
        "#);
        for frame in 1..=80 {
            if frame == 7 {
                run(&vm, &engine, r#"
                    local a, b = workspace.Below, workspace.Above
                    a:ApplyImpulse(Vector3.new(a.AssemblyMass * 0.320, 0, 0))
                    b:ApplyImpulse(Vector3.new(b.AssemblyMass * 0.322, 0, 0))
                "#);
            }
            scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            if frame == 30 {
                run(&vm, &engine, "assert(math.abs(workspace.Below.Position.X - 0.128000006) < 1e-6)");
            }
            if matches!(frame, 31 | 32 | 80) {
                run(&vm, &engine, r#"
                    local p = workspace.Below
                    assert(math.abs(p.Position.X - 0.133333340) < 1e-6, tostring(p.Position.X))
                    assert(math.abs(p.AssemblyLinearVelocity.X - 0.319999993) < 1e-7)
                "#);
            }
        }
        run(&vm, &engine, "assert(math.abs(workspace.Above.Position.X - 0.397133023) < 1e-6)");
    }

    #[test]
    fn nextgen_sleep_uses_corrected_motion_and_checks_again_after_the_first_window() {
        let world = InstanceId { index: 0, generation: 1 };
        let mut bodies = Bodies::default();
        let mut membership = Sleep::default();
        let mut checks = SleepChecks::default();
        for index in 1..=4 {
            let part = InstanceId { index, generation: 1 };
            let body = Body { mass: 8.0, centre: Vec3::ZERO, inertia: Mat3::from_diagonal(Vec3::splat(16.0 / 3.0)) };
            let id = bodies.add(world, &[part], body, false);
            bodies.meta[id].stride = 4;
            bodies.meta[id].contact = true;
            bodies.meta[id].first = false;
        }
        membership.reserve(4);
        for frame in 0..48 {
            let schedule = Schedule { first: frame * 4, count: 4, slice: 0, frame_dt: 1.0 / 60.0 };
            // A supported box creeps toward the support in the velocity stage. The pose
            // stage cancels most of that motion, as in the Studio 100:1 stack.
            for id in 0..4 {
                if membership.sleeping(id) { continue; }
                let speed = [0.320, 0.322, 0.05, if frame < 32 { 0.4 } else { 0.2 }][id];
                let reported = if id == 2 { 0.661 } else { speed };
                bodies.meta[id].start = bodies.pos[id];
                bodies.meta[id].last_linear = Vec3::X * reported;
                bodies.pos[id] += Vec3::X * (speed / 60.0);
                bodies.velocity.linear[id] = Vec3::X * reported;
            }
            checks.finish(&mut membership, &mut bodies, schedule, 196.2);
            bodies.compact_awake(&membership);
            if frame == 29 { assert_eq!(bodies.awake.len(), 4); }
            if frame == 30 {
                assert!(membership.sleeping(0) && membership.sleeping(2));
                assert!(!membership.sleeping(1) && !membership.sleeping(3));
                assert_eq!(bodies.velocity.linear[2].x, 0.661);
            }
        }
        assert!(membership.sleeping(3));
        assert!(!membership.sleeping(1));
    }

    #[test]
    fn nextgen_sleep_keeps_a_free_body_awake_under_gravity() {
        // A body with a quiet history sleeps at its first check when something holds it or there is
        // no gravity; a free one under gravity stays awake (bounce/first-impact-and-rest, Ball2 r1).
        for (gravity, contact, constrained, sleeps) in
            [(196.2, false, false, false), (0.0, false, false, true), (196.2, true, false, true), (196.2, false, true, true)] {
            let mut bodies = Bodies::default();
            let mut membership = Sleep::default();
            let mut checks = SleepChecks::default();
            let part = InstanceId { index: 1, generation: 1 };
            let body = Body { mass: 8.0, centre: Vec3::ZERO, inertia: Mat3::from_diagonal(Vec3::splat(16.0 / 3.0)) };
            let id = bodies.add(InstanceId { index: 0, generation: 1 }, &[part], body, false);
            bodies.meta[id].stride = 4;
            bodies.meta[id].first = false;
            membership.reserve(1);
            for frame in 0..31 {
                bodies.meta[id].contact = contact;
                bodies.meta[id].constrained = constrained;
                bodies.meta[id].start = bodies.pos[id];
                checks.finish(&mut membership, &mut bodies, Schedule { first: frame * 4, count: 4, slice: 0, frame_dt: 1.0 / 60.0 }, gravity);
            }
            assert_eq!(membership.sleeping(id), sleeps, "gravity {gravity} contact {contact} constrained {constrained}");
        }
    }

    #[test]
    fn nextgen_sleep_moved_support_holds_only_that_check() {
        // probe-core-o/sleep-map: a platform CFramed before every frame keeps its box awake. Once it stops, the box
        // sleeps on its next check without starting its age again. A free 60 Hz body is checked every frame
        // (material-pairs/sample-slide), so it sleeps on frame 31, right after the held frame-30 check; so does one a mover
        // drives alone (mover-props/bodyposition-reached-target). The same box tied to another part by a constraint row is
        // checked every other frame (constraint-props/prismatic-limit-restitution): frame 32.
        use super::super::super::rate::RateLink;
        for (link, name, asleep_from) in [(RateLink::Free, "free", 31), (RateLink::IndependentDrive, "mover", 31), (RateLink::Source, "tied", 32)] {
            let mut bodies = Bodies::default();
            let mut membership = Sleep::default();
            let mut checks = SleepChecks::default();
            let part = InstanceId { index: 1, generation: 1 };
            let body = Body { mass: 8.0, centre: Vec3::ZERO, inertia: Mat3::from_diagonal(Vec3::splat(16.0 / 3.0)) };
            let id = bodies.add(InstanceId { index: 0, generation: 1 }, &[part], body, false);
            bodies.meta[id].stride = 4;
            bodies.meta[id].first = false;
            membership.reserve(1);
            for frame in 0..33 {
                if frame <= 30 { checks.hold_moved_support(id); }
                bodies.meta[id].contact = true;
                bodies.meta[id].rate_link = link;
                bodies.meta[id].start = bodies.pos[id];
                checks.finish(&mut membership, &mut bodies, Schedule { first: frame * 4, count: 4, slice: 0, frame_dt: 1.0 / 60.0 }, 196.2);
                assert_eq!(membership.sleeping(id), frame >= asleep_from, "{name}, frame {frame}");
            }
        }
    }

    #[test]
    fn nextgen_sleep_skips_a_humanoid_driven_assembly() {
        // characters/ferry-passenger, measure-humanoid/vertical-reach: a rig its Humanoid drives takes no sleep check.
        // Once nothing drives it (frame 40 here), its age starts again and it sleeps on its first check, 30 frames on.
        let mut bodies = Bodies::default();
        let mut membership = Sleep::default();
        let mut checks = SleepChecks::default();
        let part = InstanceId { index: 1, generation: 1 };
        let body = Body { mass: 8.0, centre: Vec3::ZERO, inertia: Mat3::from_diagonal(Vec3::splat(16.0 / 3.0)) };
        let id = bodies.add(InstanceId { index: 0, generation: 1 }, &[part], body, false);
        bodies.meta[id].stride = 4;
        bodies.meta[id].first = false;
        membership.reserve(1);
        for frame in 0..72 {
            bodies.meta[id].humanoid = frame < 40;
            bodies.meta[id].contact = true;
            bodies.meta[id].start = bodies.pos[id];
            checks.finish(&mut membership, &mut bodies, Schedule { first: frame * 4, count: 4, slice: 0, frame_dt: 1.0 / 60.0 }, 196.2);
            assert_eq!(membership.sleeping(id), frame >= 70, "frame {frame}");
        }
    }
}

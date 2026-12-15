//! Studio 0.749 zz-probe/twin-clock (CORE-O, residues 0-3, gravity 0): a 4-stud cube stepping at 60 Hz and a 1-stud cube
//! stepping at 120 Hz fly together along x, 1 to 20 studs apart in z. While they share an eight-stud contact cell, a
//! body's last step of the frame (the one whose pose is published) that holds the other body's start inside the frame
//! keeps its impulse, but its pose stops at that start and the rest of the step is lost. At residues 0 and 3 the big cube
//! advances half its velocity's distance a frame. On the birth frame at residue 0 the small cube's last step (ticks 2-4)
//! loses tick 3 to the big cube's last 240 Hz tick; at residue 1 its middle step (ticks 1-3) holds the big cube's tick 2
//! and loses nothing, so an earlier step is never trimmed. Lanes 1, 3 and 6 studs apart couple on frames 2-17 and 22-25
//! and part as their x cells drift apart; 10 and 20 never couple; residues 1 and 2 lose nothing after the birth frame.
//!
//! The same loss is EVENTS-O's newborn tick (TRIAGE-O triage-wa/newborn-interest, -reach, -gravity, -spin, -tumble,
//! fuzz-nextgen-cuts/newborn-touch, nextgen-triage/touch-watch-newborn-host): a free part made in world phase 0 steps its
//! 240 Hz birth ticks inside a 60 Hz neighbour's step, and the neighbour keeps 3 of its 4 ticks of pose. The pose stops
//! at the latest mate start inside the step. In phases 1 to 3 the newborn reaches the grid before the neighbour's step
//! starts, and nothing is lost. The pair must meet in the broadphase: both collidable, or a Touched or TouchEnded
//! connection on either side (a CanCollide=false ball beside a newborn loses nothing without one; queries alone don't
//! count). Collidable means the broadphase's pair filter: two shapes whose collision groups collide and that no
//! NoCollisionConstraint excludes (perf-baseline/debris-100: newborn shards of a group that doesn't collide with itself
//! fly their birth frames exactly as Studio does, side by side). The cell test is the broadphase's padded one (`broad::contact_cells`) on each step's own swept bounds: the
//! stepping body's from its step start, the mate's over the step it starts (newborn-reach fits it to the stud). A
//! ball's cell is its sphere's bounds, not its turned cube's: in bounce-pads/touched-launch (residue 3, frame 87, both
//! takes) the launched 2-stud ball, turned 45 degrees and stepping finer than 60 Hz, would share the falling 60 Hz
//! block's cell through its cube (1.407 studs half height) but not through its sphere, and the block keeps its whole
//! step.
//!
//! The trimmed body's flight is replayed with a zero-length last step whose overlap rewinds the cut ticks, as
//! `gravity::flight_steps` interpolates between two rounded poses: Studio's pose rounds the same way (newborn-gravity exact at
//! 198 studs), and a tumbling body keeps its momentum and publishes its angular velocity at the rewound pose. AERO-O's
//! fluid-forces/plate-glide (a fluid plate beside a drag-free twin) is the same loss (1.54 -> 0.25 studs). Bodies whose
//! flight prediction is published (not in contact, constrained or driven) take part, as trimmed and as mates; a contact
//! body's starts are untested. R_ENGINE_NEXTGEN_CELL_TRIM=0 turns it off.
use std::{ops::Range, rc::Rc};
use glam::{Mat3, Quat, Vec3};
use crate::world::{aero, gravity};
use super::{body::{Bodies, BodyId}, broad::{self, Broad}, collide};
use super::events::Exclusions;

pub(super) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_CELL_TRIM, &ON, |v| v.is_none_or(|v| v != "0"))
}

/// What `gravity::flight_steps` took for one body, to replay its flight when it is trimmed.
pub(super) struct Replay {
    pub input: gravity::Input,
    pub body: Option<gravity::Body>,
    pub single: Option<gravity::SinglePartFlight>,
    pub drift: gravity::FlightDrift,
    /// The fluid surface, the air, the flight's start rotation, centre and mass, and whether its shielding acts
    /// (`aero::Flight`).
    pub aero: Option<(Rc<aero::AeroBody>, aero::Air, Mat3, Vec3, f32, bool)>,
    /// A NextGen assembly's world centre at the start of the frame, which its flight steps (`gravity::FlightRules::centre`).
    pub centre: Option<Vec3>,
    /// A NextGen assembly's root position and offset from the centre, which an unturned flight steps from
    /// (`gravity::FlightRules::root`).
    pub root: Option<(Vec3, Vec3)>,
}

/// One flight step: its first tick, width and rewind in fine ticks, its displacement from the frame-start pose when it
/// starts, and the velocity it moves at.
#[derive(Clone, Copy)]
struct Step { at: usize, width: usize, overlap: usize, before: Vec3, velocity: Vec3 }

impl Step {
    fn reach(self) -> Vec3 { self.velocity * (self.width as f32 / 240.0) }
}

struct Flight {
    id: BodyId,
    lo: Vec3,
    hi: Vec3,
    collide: bool,
    interest: bool,
    steps: Range<usize>,
    gravity: Range<usize>,
    replay: Replay,
    cells: (Vec3, Vec3),
}

impl Flight {
    /// The cells of the body's bounds swept over one step.
    fn step_cells(&self, step: Step) -> (Vec3, Vec3) {
        let (from, to) = (step.before, step.before + step.reach());
        broad::contact_cells(self.lo + from.min(to), self.hi + from.max(to))
    }

    /// Whether the two bodies meet in the broadphase: either side has touch interest, or two of their shapes pass the
    /// broadphase's solid filter (both collide, their collision groups collide, no NoCollisionConstraint between them).
    fn meets(&self, other: &Self, bodies: &Bodies, exclusions: &Exclusions) -> bool {
        if self.interest || other.interest { return true; }
        if !(self.collide && other.collide) { return false; }
        let shapes = |id: BodyId| &bodies.shapes[bodies.meta[id].shapes.clone()];
        shapes(self.id).iter().any(|a| a.collidable && shapes(other.id).iter()
            .any(|b| b.collidable && a.allows(b) && !exclusions.contains(a.part, b.part)))
    }
}

fn share(a: (Vec3, Vec3), b: (Vec3, Vec3)) -> bool { a.0.cmple(b.1).all() && b.0.cmple(a.1).all() }

/// A body's broadphase bounds (shapes that collide or can be touched; a ball by its sphere), whether it collides, and
/// whether it has touch interest.
fn cell_shape(bodies: &Bodies, id: BodyId) -> Option<(Vec3, Vec3, bool, bool)> {
    let (mut lo, mut hi, mut collide, mut interest) = (Vec3::INFINITY, Vec3::NEG_INFINITY, false, false);
    for shape in &bodies.shapes[bodies.meta[id].shapes.clone()] {
        if !(shape.collidable || shape.can_touch || shape.interested) { continue; }
        let (l, h) = match shape.shape {
            collide::Shape::Ball { r } => {
                let centre = shape.pose.pos + shape.pose.rot * shape.centre;
                (centre - Vec3::splat(r), centre + Vec3::splat(r))
            }
            _ => Broad::collider_bounds(shape),
        };
        (lo, hi) = (lo.min(l), hi.max(h));
        collide |= shape.collidable;
        interest |= shape.interested;
    }
    (lo.is_finite() && hi.is_finite()).then_some((lo, hi, collide, interest))
}

/// This frame's free-flight steps, logged as prepare predicts them.
#[derive(Default)]
pub(super) struct Log {
    flights: Vec<Flight>,
    steps: Vec<Step>,
    open: usize,
    gravity_from: usize,
    replay: Option<Replay>,
    broken: bool,
}

impl Log {
    pub fn begin(&mut self, replay: Replay, gravity_from: usize) {
        self.open = self.steps.len();
        self.gravity_from = gravity_from;
        self.replay = Some(replay);
        self.broken = false;
    }

    /// A step starts at `at`; `velocity` is what the previous step left. A step that rewinds the one before it (a rate
    /// change inside the frame) leaves the body out of the cell test.
    pub fn step(&mut self, at: usize, width: usize, overlap: usize, velocity: Vec3) {
        let before = match self.steps[self.open..].last_mut() {
            Some(previous) => {
                previous.velocity = velocity;
                previous.before + previous.reach()
            }
            None => Vec3::ZERO,
        };
        self.broken |= overlap > 0;
        self.steps.push(Step { at, width, overlap, before, velocity: Vec3::ZERO });
    }

    pub fn finish(&mut self, bodies: &Bodies, id: BodyId, gravity_to: usize) {
        let steps = self.open..self.steps.len();
        let replay = self.replay.take();
        let (Some(replay), Some((lo, hi, collide, interest))) = (replay, cell_shape(bodies, id)) else {
            self.steps.truncate(self.open);
            return;
        };
        if self.broken || steps.is_empty() {
            self.steps.truncate(self.open);
            return;
        }
        self.steps[steps.end - 1].velocity = bodies.meta[id].predicted.linear;
        let gravity = self.gravity_from..gravity_to;
        self.flights.push(Flight { id, lo, hi, collide, interest, steps, gravity, replay, cells: (Vec3::ZERO, Vec3::ZERO) });
    }

    /// The latest tick inside `a`'s last step, before `end`, where `b` starts a step that shares its cells (0: none).
    fn cut(&self, a: &Flight, b: &Flight, end: usize) -> usize {
        let step = self.steps[a.steps.end - 1];
        let mut kept = 0;
        for &mate in &self.steps[b.steps.clone()] {
            if mate.at <= step.at || mate.at >= step.at + step.width || mate.at >= end { continue; }
            let offset = mate.at - step.at;
            if offset > kept && share(a.step_cells(step), b.step_cells(mate)) { kept = offset; }
        }
        kept
    }

    /// The body's flight again, with a zero-length last step whose overlap rewinds `lost` seconds of the last step.
    fn replay(&self, flight: &Flight, samples: &[Vec3], lost: f32) -> gravity::Motion {
        let r = &flight.replay;
        let mut steps = self.steps[flight.steps.clone()].iter()
            .map(|s| (s.width as f32 / 240.0, s.overlap as f32 / 240.0))
            .chain(std::iter::once((0.0, lost)));
        let samples = &samples[flight.gravity.clone()];
        let last = samples.last().copied().unwrap_or(Vec3::ZERO);
        let mut sampled = samples.iter().copied();
        let fluid = r.aero.as_ref().map(|(surface, air, start_rot, start_centre, mass, shield)| aero::Flight {
            body: surface.as_ref(), air: *air, start_rot: *start_rot, start_centre: *start_centre, mass: *mass,
            shield: *shield,
        });
        let mut drift = r.drift;
        let gravity = |_: Quat, _: Vec3| sampled.next().unwrap_or(last);
        gravity::flight_steps::<true>(r.input, r.body, (gravity, |_: Quat, _: Vec3, _: f32| None), r.single, &mut drift,
            gravity::FlightRules { next_generation: true, aero: fluid,
                centre: r.centre,
                root: r.root }, |_, _| steps.next()).0
    }
}

/// The frame's flight log and the gravity each logged step sampled.
#[derive(Default)]
pub(super) struct CellTrim {
    log: Log,
    gravity: Vec<Vec3>,
}

impl CellTrim {
    pub fn clear(&mut self) {
        self.log.flights.clear();
        self.log.steps.clear();
        self.gravity.clear();
    }

    pub fn split(&mut self) -> (&mut Log, &mut Vec<Vec3>) { (&mut self.log, &mut self.gravity) }

    /// Trims the published flight of every body whose last step holds a cell-mate's start before the frame's `end`.
    pub fn apply(&mut self, bodies: &mut Bodies, exclusions: &Exclusions, end: usize) {
        let log = &mut self.log;
        let mut flights = std::mem::take(&mut log.flights);
        flights.retain(|f| {
            let m = &bodies.meta[f.id];
            bodies.live(f.id) && m.prepared && !m.held && !(m.contact || m.constrained || m.rate_link.has_source())
        });
        if flights.len() >= 2 {
            for f in &mut flights {
                let (mut lo, mut hi) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
                for &step in &log.steps[f.steps.clone()] {
                    let cells = f.step_cells(step);
                    (lo, hi) = (lo.min(cells.0), hi.max(cells.1));
                }
                f.cells = (lo, hi);
            }
            flights.sort_unstable_by(|a, b| a.cells.0.x.total_cmp(&b.cells.0.x));
            // The ticks each body's last step keeps (0: the whole step).
            let mut kept = vec![0; flights.len()];
            for (i, a) in flights.iter().enumerate() {
                for (j, b) in flights.iter().enumerate().skip(i + 1) {
                    if b.cells.0.x > a.cells.1.x { break; }
                    if a.id == b.id || !a.meets(b, bodies, exclusions) || !share(a.cells, b.cells) || bodies.meta[a.id].world != bodies.meta[b.id].world {
                        continue;
                    }
                    kept[i] = kept[i].max(log.cut(a, b, end));
                    kept[j] = kept[j].max(log.cut(b, a, end));
                }
            }
            for (flight, kept) in flights.iter().zip(kept) {
                if kept == 0 { continue; }
                let width = log.steps[flight.steps.end - 1].width;
                bodies.meta[flight.id].predicted = log.replay(flight, &self.gravity, (width - kept) as f32 / 240.0);
            }
        }
        flights.clear();
        log.flights = flights;
        log.steps.clear();
        self.gravity.clear();
    }
}

#[cfg(test)]
mod tests {
    use crate::{Engine, Options, PhysicsSolver, RunContext, world::tests::run};

    #[test]
    fn nextgen_free_part_loses_the_pose_past_a_cell_mates_start() {
        // Studio 0.749 zz-probe/twin-clock, lane g6 (CORE-O): gravity 0, a 4-stud cube (60 Hz at 60 stud/s) and a 1-stud
        // cube (120 Hz) fly at (60, 0, 0) with 6 studs between them in z, in one eight-stud cell. At residue 0 the big
        // cube's 60 Hz step spans the small cube's start on tick 2: its velocity stays 60, and its pose stops at that
        // tick, half a stud a frame on frames 2-17. On the birth frame the small cube's last step (ticks 2-4) loses tick 3
        // to the big cube's last 240 Hz tick (0.75). At residue 1 the small cube's middle birth step (ticks 1-3) holds the
        // big cube's tick 2 and loses nothing (1.25, as alone), and later frames lose nothing. At residue 2 the small cube
        // starts on the big one's start. A big cube alone flies a stud a frame.
        let expected: [(u8, f32, f32, f32); 3] = [(0, 1.0, 0.75, 0.5), (1, 1.75, 1.25, 1.0), (2, 1.5, 1.0, 1.0)];
        for (residue, born_big, born_small, big) in expected {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(residue), None);
            run(&vm, &engine, r#"
                workspace.Gravity = 0
                for _, item in {{"Big", 4, 0}, {"Small", 1, 8.5}, {"Solo", 4, 400}} do
                    local name, side, z = table.unpack(item)
                    local p = Instance.new("Part")
                    p.Name, p.Size, p.Position = name, Vector3.one * side, Vector3.new(0, 50, z)
                    p.Parent = workspace
                    p.AssemblyLinearVelocity = Vector3.new(60, 0, 0)
                end
            "#);
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            run(&vm, &engine, &format!(r#"
                for name, want in {{Big = {born_big}, Small = {born_small}, Solo = {born_big}}} do
                    local x = workspace[name].Position.X
                    assert(math.abs(x - want) < 1e-4, string.format("residue {residue} birth frame: %s at %.6f", name, x))
                end
            "#));
            for frame in 2..=12 {
                run(&vm, &engine, r#"for _, p in workspace:GetChildren() do if p:IsA("Part") then p:SetAttribute("PriorX", p.Position.X) end end"#);
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                run(&vm, &engine, &format!(r#"
                    for name, want in {{Big = {big}, Small = 1, Solo = 1}} do
                        local p = workspace[name]
                        local moved = p.Position.X - p:GetAttribute("PriorX")
                        assert(math.abs(moved - want) < 1e-4, string.format("residue {residue} frame {frame}: %s moved %.6f", name, moved))
                        assert(p.AssemblyLinearVelocity == Vector3.new(60, 0, 0), name)
                    end
                "#));
            }
        }
    }

    #[test]
    fn cell_mates_of_a_group_that_ignores_itself_lose_nothing() {
        // perf-baseline/debris-100: shards in a collision group that doesn't collide with itself never meet in the
        // broadphase. twin-clock's lane at residue 0 in such a group: both cubes fly as alone (a stud a frame, no tick lost
        // on the birth frame).
        let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
            mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
        let vm = mlua::Lua::new();
        crate::lua::start(&vm, &engine).unwrap();
        super::super::set_test_clock(&engine, Some(0), None);
        run(&vm, &engine, r#"
            workspace.Gravity = 0
            local PhysicsService = game:GetService("PhysicsService")
            PhysicsService:RegisterCollisionGroup("Ghost")
            PhysicsService:CollisionGroupSetCollidable("Ghost", "Ghost", false)
            for _, item in {{"Big", 4, 0}, {"Small", 1, 8.5}} do
                local name, side, z = table.unpack(item)
                local p = Instance.new("Part")
                p.Name, p.Size, p.Position, p.CollisionGroup = name, Vector3.one * side, Vector3.new(0, 50, z), "Ghost"
                p.Parent = workspace
                p.AssemblyLinearVelocity = Vector3.new(60, 0, 0)
            end
        "#);
        for frame in 1..=6 {
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            run(&vm, &engine, &format!(r#"
                for _, name in {{"Big", "Small"}} do
                    local x = workspace[name].Position.X
                    assert(math.abs(x - {frame}) < 1e-4, string.format("frame {frame}: %s at %.6f", name, x))
                end
            "#));
        }
    }

    #[test]
    fn a_turned_ball_meets_cell_mates_by_its_sphere() {
        // Studio 0.749 bounce-pads/touched-launch, residue 3, frame 87: a ball turned 45 degrees shares a 60 Hz block's
        // cell through its turned cube but not through its sphere, and the block keeps its whole step. Here, at residue 0
        // and gravity 0, a 4-stud cube (60 Hz) and a 1-stud ball fly at (60, 0, 0); the cube's lowest cell starts at
        // y 40. The ball at y 39.1, turned 45 degrees about x, reaches 39.807 + 0.3 pad through its cube and 39.9 through
        // its sphere: the cube flies a stud a frame. At y 39.5 its sphere reaches 40.3 and the cube loses the ticks after
        // the ball's start inside its step.
        for (y, keeps) in [(39.1f32, true), (39.5, false)] {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration),
                mode: "play".into(), run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(0), None);
            run(&vm, &engine, &format!(r#"
                workspace.Gravity = 0
                local big = Instance.new("Part")
                big.Name, big.Size, big.Position = "Big", Vector3.one * 4, Vector3.new(0, 50, 0)
                big.Parent = workspace
                local ball = Instance.new("Part")
                ball.Name, ball.Shape, ball.Size = "Ball", Enum.PartType.Ball, Vector3.one
                ball.CFrame = CFrame.new(0, {y}, 0) * CFrame.Angles(math.rad(45), 0, 0)
                ball.Parent = workspace
                for _, p in {{big, ball}} do p.AssemblyLinearVelocity = Vector3.new(60, 0, 0) end
            "#));
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            for frame in 2..=8 {
                run(&vm, &engine, r#"workspace.Big:SetAttribute("PriorX", workspace.Big.Position.X)"#);
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                run(&vm, &engine, &format!(r#"
                    local big = workspace.Big
                    local moved = big.Position.X - big:GetAttribute("PriorX")
                    local keeps = math.abs(moved - 1) < 1e-4
                    assert(keeps == {keeps}, string.format("ball at y {y}, frame {frame}: Big moved %.6f", moved))
                    assert(big.AssemblyLinearVelocity == Vector3.new(60, 0, 0))
                "#));
            }
        }
    }

    #[test]
    fn a_newborn_free_part_costs_interested_neighbours_one_pose_tick_in_world_phase_zero() {
        // EVENTS-O, Studio 0.749 NextGen, TRIAGE-O triage-wa/newborn-interest and newborn-reach (2 takes, residues 0 and
        // 1): a ball at 30 studs/s, CanCollide=false, moves 0.375 instead of 0.5 in the frame a free 3x3x3 part is made in
        // its eight-stud cell, with a Touched or TouchEnded connection on either side; velocity unchanged. Phase 1 never
        // loses the tick. Lanes: (name, newborn x, anchored newborn, TouchEnded on the ball, Touched on the newborn, loses
        // at phase 0)
        let lanes = [
            ("Watch", 48.0, false, true, false, true),
            ("HostWatch", 48.0, false, false, true, true),
            ("Near", 52.0, false, true, false, true),
            ("Far", 58.0, false, true, false, false),
            ("Anchored", 48.0, true, true, false, false),
            ("Quiet", 48.0, false, false, false, false),
        ];
        for phase in [0u8, 1] {
            let engine = Engine::new(Options { physics: true, physics_solver: Some(PhysicsSolver::NextGeneration), mode: "play".into(),
                run_context: RunContext::Server, local_player: false, ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            crate::lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(phase), None);
            let mut script = String::from("workspace.Gravity = 0\n");
            for (i, (name, _, _, watch, _, _)) in lanes.iter().enumerate() {
                script += &format!(r#"
                    local b = Instance.new("Part")
                    b.Name, b.Shape, b.Size, b.CanCollide, b.Position = "{name}", Enum.PartType.Ball, Vector3.one * 2, false, Vector3.new(47, 40, {z})
                    b.Parent = workspace
                    if {watch} then b.TouchEnded:Connect(function() end) end
                "#, z = 24 * i);
            }
            run(&vm, &engine, &script);
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            run(&vm, &engine, &lanes.iter().map(|l| format!("workspace.{}.AssemblyLinearVelocity = Vector3.new(30, 0, 0)\n", l.0)).collect::<String>());
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            let mut script = String::new();
            for (i, (name, x, anchored, _, host_watch, _)) in lanes.iter().enumerate() {
                script += &format!(r#"
                    assert(workspace.{name}.Position.X == 47.5, "{name} " .. workspace.{name}.Position.X)
                    local h = Instance.new("Part")
                    h.Name, h.Shape, h.Size, h.Anchored, h.CFrame = "{name}Host", Enum.PartType.Cylinder, Vector3.one * 3, {anchored}, CFrame.new({x}, 40, {z})
                    h.Parent = workspace
                    if {host_watch} then h.Touched:Connect(function() end) end
                "#, z = 24 * i);
            }
            run(&vm, &engine, &script);
            crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
            for (name, _, _, _, _, loses) in lanes {
                let x = if loses && phase == 0 { 47.875 } else { 48.0 };
                run(&vm, &engine, &format!(r#"
                    local b = workspace.{name}
                    assert(b.Position.X == {x}, "phase {phase} {name} " .. b.Position.X)
                    assert(b.AssemblyLinearVelocity.X == 30, "phase {phase} {name} v " .. b.AssemblyLinearVelocity.X)
                "#));
            }
        }
    }
}

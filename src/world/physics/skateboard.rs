//! SkateboardPlatform's own force (spec/skateboard.md). Studio applies it to a board that is an assembly by itself, on
//! both solvers, as an acceleration that joins gravity in the same integration.
use glam::{Mat3, Quat, Vec3};
use crate::{ClassId, InstanceId, NameId, State};

/// Throttle's force along the LookVector while the board's forward speed is below `DRIVE_SPEED`.
/// measure-movers/skateboard-floor, BoardThrottle (Studio 0.749 NextGen and 0.747): the 5.6-mass board gains
/// −4.48088 stud/s a frame against 1.4715 of kinetic friction, 357.14 stud/s² = 2000/5.6, on every residue.
const DRIVE_FORCE: f32 = 2000.0;
/// The drive stays off on a frame that starts at 40.33 or 40.39 stud/s forward and pushes at 38.86 and 38.92.
const DRIVE_SPEED: f32 = 40.0;
/// Steer's turn controller (measure-movers/skateboard-steer-air and -heavy, Studio 0.749 NextGen and 0.747, every take
/// identical): each solver step it pushes the spin about the board's UpVector toward a target turn rate with a torque of
/// 25000 per rad/s of difference, at most 25000. The density-5 and density-20 4x1x8 boards (inertia 1067 and 4267) follow
/// the same 25000 gain; a 2x1x4 board (inertia 9.33) overshoots every step and swings between +33.1 and -11.6 rad/s.
const STEER_GAIN: f32 = 25000.0;
const STEER_TORQUE: f32 = 25000.0;
/// The target turns the other way to Steer (Steer 1 turns right, about -UpVector) and grows by 0.005 rad/s every solver
/// step, from 0.0175 on the first: -0.0175, -0.0225, ... -0.7075 at PH149, with no cap, on 60 Hz and 120 Hz steps alike
/// (skateboard-steer-air-gravity-196 at 120 Hz fits only a per-step ramp). Steer 2 turns exactly as Steer 1, and going
/// from 1 to 2 or 2 to 1 carries the ramp on (skateboard-steer-air-transitions).
const STEER_START: f32 = 0.0125;
const STEER_RAMP: f32 = 0.005;

#[derive(Clone, Copy)]
pub(super) struct Names { class: ClassId, throttle: NameId, steer: NameId }

impl Names {
    pub fn resolve(r: &crate::Reflection) -> Option<Self> {
        Some(Self { class: r.class_id("SkateboardPlatform")?, throttle: r.name_id("Throttle")?, steer: r.name_id("Steer")? })
    }
}

/// The board's axes in its body frame, the Throttle read at the start of the frame and Steer's turn controller.
#[derive(Clone, Copy)]
pub(super) struct Board {
    up: Vec3,
    look: Vec3,
    pub throttle: f32,
    steer: i32,
    /// The turn rate the controller aims for, about UpVector. None until Steer is first set to a value other than 0,
    /// and again once Steer 0 has walked it all the way back.
    turn: Option<f32>,
    /// Steps the ramp has taken: one more for each step with Steer, one fewer for each step with Steer 0.
    ramp: i32,
    /// Steer changed sign to a value other than 0 at the start of the last frame: the controller starts again this frame.
    restart: bool,
}

impl Board {
    /// A board that makes up a single-part assembly. Its part's rotation is `part` in the body frame.
    pub fn of(state: &State, names: Option<Names>, part: InstanceId, rotation: Mat3) -> Option<Self> {
        let names = names?;
        (state.dom.class_of(part) == names.class).then(|| Self { up: rotation.y_axis, look: -rotation.z_axis, throttle: 0.0, steer: 0, turn: None, ramp: 0, restart: false })
    }

    pub fn read(&mut self, state: &State, names: Option<Names>, part: InstanceId) {
        let Some(names) = names else { return };
        self.throttle = state.dom.number(part, names.throttle).unwrap_or(0.0) as f32;
        let steer = state.dom.number(part, names.steer).unwrap_or(0.0) as i32;
        if std::mem::take(&mut self.restart) {
            self.turn = Some(self.steer.signum() as f32 * -STEER_START);
            self.ramp = -1;
        }
        // skateboard-steer-air-heavy SteerSequence: the frame after Steer goes from 1 to -1 (or 0 to 1) takes no steer
        // torque at all and the next starts the ramp again. A change within one sign (1 to 2) changes nothing, and
        // Steer 0 keeps the controller while its target walks back (skateboard-steer-air-transitions).
        if steer.signum() != 0 && steer.signum() != self.steer.signum() {
            self.turn = None;
            self.restart = true;
        }
        self.steer = steer;
    }

    pub fn steering(&self) -> bool { self.turn.is_some() }

    /// Advances the turn controller by one solver step of `h` seconds for the board turned by `rotation`, spinning at
    /// `spin` at the start of the step, and returns its angular impulse. Studio adds it after the step's spin damping.
    pub fn steer(&mut self, rotation: Mat3, spin: Vec3, h: f32) -> Option<Vec3> {
        let turn = self.turn.as_mut()?;
        match self.steer.signum() {
            // skateboard-steer-air-transitions Steer1To0Kick: Steer 0 at PH20 walks the target back from -0.0575 by 0.005
            // a step to -0.0175, and the step after takes no torque: the board coasts at -0.0249 rad/s, and a spin
            // given at PH60 decays as on a board that never steered.
            0 if self.ramp == 0 => {
                self.turn = None;
                return None;
            }
            0 => {
                self.ramp -= 1;
                let back = turn.signum() * -STEER_RAMP;
                *turn += back;
            }
            sign => {
                self.ramp += 1;
                *turn -= sign as f32 * STEER_RAMP;
            }
        }
        let up = rotation * self.up;
        let torque = (STEER_GAIN * (*turn - spin.dot(up))).clamp(-STEER_TORQUE, STEER_TORQUE);
        Some(up * (torque * h))
    }

    /// `steer` for a body that has turned by `turn` from `rotation` during a free flight.
    pub fn steer_in_flight(&mut self, rotation: Mat3, turn: Quat, spin: Vec3, h: f32) -> Option<Vec3> {
        let rotation = if turn == Quat::IDENTITY { rotation } else { Mat3::from_quat(turn) * rotation };
        self.steer(rotation, spin, h)
    }

    /// The board's acceleration in place of gravity `g`, with the body turned by `rotation`, moving at `linear`.
    ///
    /// measure-movers/skateboard-air (Studio 0.749 NextGen, 4 residues, and 0.747): a free board falls at g along its
    /// own −UpVector plus 0.5·g, with no torque. Upright 1.5 g down, upside down 0.5 g up, on its side (1, −0.5)·g,
    /// nose down (0, −0.5, −1)·g, tilted 30° (0.5, −1.366)·g; the same for density 0.3 and 5, a 4×1×8 board and the
    /// default 4×1.2×2, and at Gravity 50 (skateboard-air-gravity-50). On a floor it presses with 1.5·m·g
    /// (skateboard-floor: a pushed board stops after 3.48 studs where a Part stops after 5.20).
    pub fn acceleration(&self, rotation: Mat3, g: Vec3, linear: Vec3, mass: f32) -> Vec3 {
        let up = rotation * self.up;
        let mut a = up * -g.length() + g * 0.5;
        if self.throttle != 0.0 {
            let look = rotation * self.look;
            if linear.dot(look) * self.throttle.signum() < DRIVE_SPEED * self.throttle.abs() {
                a += look * (DRIVE_FORCE * self.throttle / mass);
            }
        }
        a
    }
}

#[cfg(test)]
mod tests {
    use crate::{Engine, Options, PhysicsSolver, RunContext, lua, world::tests::run};

    #[test]
    fn skateboard_falls_along_its_own_down_axis_on_both_solvers() {
        for solver in [PhysicsSolver::Legacy, PhysicsSolver::NextGeneration] {
            let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server,
                physics_solver: Some(solver), ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(0), None);
            run(&vm, &engine, r#"
                local function make(class, name, x, cf)
                    local p = Instance.new(class)
                    p.Name, p.Size, p.CFrame, p.Parent = name, Vector3.new(2, 1, 4), CFrame.new(x, 300, 0) * cf, workspace
                end
                make("Part", "Plain", 0, CFrame.identity)
                make("SkateboardPlatform", "Upright", 30, CFrame.identity)
                make("SkateboardPlatform", "UpsideDown", 60, CFrame.Angles(0, 0, math.pi))
                make("SkateboardPlatform", "OnSide", 90, CFrame.Angles(0, 0, math.pi / 2))
            "#);
            for _ in 0..3 { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
            run(&vm, &engine, r#"
                local g = workspace.Plain.AssemblyLinearVelocity.Y
                assert(g < 0)
                local function near(v, want) assert((v - want).Magnitude < 1e-3 * math.abs(g), tostring(v) .. " vs " .. tostring(want)) end
                near(workspace.Upright.AssemblyLinearVelocity, Vector3.new(0, 1.5 * g, 0))
                near(workspace.UpsideDown.AssemblyLinearVelocity, Vector3.new(0, -0.5 * g, 0))
                near(workspace.OnSide.AssemblyLinearVelocity, Vector3.new(-g, 0.5 * g, 0))
                assert(workspace.OnSide.AssemblyAngularVelocity.Magnitude == 0)
            "#);
        }
    }

    #[test]
    fn steer_turns_a_board_through_its_controller_on_both_solvers() {
        // measure-movers/skateboard-steer-air (Studio 0.749 NextGen and 0.747, every take): no torque on the frame Steer
        // is written, then -0.78125 rad/s (25000 * -0.0175 over the 2x1x4 board's inertia 9.33, one 60 Hz step), then
        // the controller overshoots to +33.09.
        for solver in [PhysicsSolver::Legacy, PhysicsSolver::NextGeneration] {
            let engine = Engine::new(Options { physics: true, mode: "play".into(), run_context: RunContext::Server,
                physics_solver: Some(solver), ..Options::default() }).unwrap();
            let vm = mlua::Lua::new();
            lua::start(&vm, &engine).unwrap();
            super::super::set_test_clock(&engine, Some(0), None);
            run(&vm, &engine, r#"
                workspace.Gravity = 0
                local p = Instance.new("SkateboardPlatform")
                p.Name, p.Size, p.CFrame, p.Parent = "Board", Vector3.new(2, 1, 4), CFrame.new(0, 300, 0), workspace
                _G.spins = {}
            "#);
            for _ in 0..2 { crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap(); }
            run(&vm, &engine, "workspace.Board.Steer = 1");
            for _ in 0..3 {
                crate::scheduler::step(&vm, &engine, Some(1.0 / 60.0)).unwrap();
                run(&vm, &engine, "table.insert(_G.spins, workspace.Board.AssemblyAngularVelocity)");
            }
            run(&vm, &engine, r#"
                local s = _G.spins
                assert(s[1].Magnitude == 0, tostring(s[1]))
                assert((s[2] - Vector3.new(0, -0.78125, 0)).Magnitude < 1e-4, tostring(s[2]))
                assert((s[3] - Vector3.new(0, 33.0922, 0)).Magnitude < 1e-3, tostring(s[3]))
            "#);
        }
    }
}

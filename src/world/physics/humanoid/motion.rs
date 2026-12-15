//! Legacy actuator responses measured on the synthetic R6 and R15 rigs in Studio 0.747.
use glam::Vec3;
use super::WalkInput;

/// standing-dimensions: either R6 leg can set the height. The R15 fixture's leg lengths
/// did not affect clearance; its positive HipHeight was measured for roots 1–4 studs tall.
pub(super) fn clearance(root_height: f32, hip: f32, legs: [f32; 2]) -> f32 {
    root_height * 0.5 + legs[0].max(legs[1]) + hip
}

// Motors::emit uses this measured deadband for retaining suspension and
// this vertical speed for pairing yaw on a level support (yaw-height-cadence).
pub(super) const SUPPORT_SLOP: f32 = 0.00001;
pub(super) const REST_SPEED: f32 = 0.0001;

// traction-inertia: the measured coefficient was unchanged at all three
// Workspace gravities. Traction always uses the standard gravitational scale.
const TRACTION_GRAVITY: f32 = 196.2;

pub(super) fn traction(friction: f32, mass: f32) -> f32 { friction * mass * TRACTION_GRAVITY }

pub(super) fn turn_decay(dt: f32) -> [f32; 2] {
    [dt, 2.0 * dt].map(crate::world::gravity::physical_spin_damping)
}

/// standing-height: after the first moving sample, this spring fits the 1-, 2- and
/// 4-stud raises within 0.000006 stud per recorded interval (four 0.747 traces).
pub(super) fn support_speed(error: f32, relative: f32, dt: f32) -> f32 {
    relative + spring_acceleration(error, relative) * dt
}

pub(super) fn spring_acceleration(error: f32, relative: f32) -> f32 { 3000.0 * error - 110.0 * relative }

pub(super) fn touchdown_speed(error: f32, relative: f32, dt: f32) -> f32 {
    relative + spring_acceleration(error, relative).max(-150.0 * relative) * dt
}

/// height-down: on a retained floor, dropping the setting pulled both supported rigs
/// down. At zero gravity the terminal speeds were -10.909 for T=4 and -8.1818 for T=3.
pub(super) fn lowering_speed(error: f32, velocity: f32, target: f32, gravity: f32, dt: f32) -> f32 {
    let acceleration = spring_acceleration(error.max(-0.1 * target), velocity);
    velocity + acceleration.min(-gravity) * dt
}

/// support-return-boundary and velocity-rounding: compare accelerations before
/// integrating. At 6.923079013824463 stud/s the spring equalled the stopping
/// acceleration at five masses. Multiplying the velocity by 240 changes the tie.
pub(super) fn pulls_down(error: f32, velocity: f32, target: f32, dt: f32) -> bool {
    spring_acceleration(error.max(-0.1 * target), velocity) <= -(velocity / dt)
}

/// walking and jump-arc/air-stop: the small-error velocity gain is 0.625 at 240 Hz.
/// Saturated air braking is 143 studs/s²; the floor limit varies with contact friction.
pub(super) fn drive_speed(current: Vec3, target: Vec3, acceleration: f32, dt: f32) -> Vec3 {
    let correction = (target - current) * (150.0 * dt).min(1.0);
    current + correction.clamp_length_max(acceleration * dt)
}

pub(super) const AIR_ACCELERATION: f32 = 143.0;

/// rig-comparison and both corner walks: AutoRotate holds the signed error for a
/// scheduler frame. On a level floor a 90-degree turn used 120 Hz and the
/// 122–180-degree turns used 240 Hz for at least 60 fine ticks in the high-turn sweeps.
#[derive(Clone, Copy, Default)]
pub(super) struct Turning {
    frame: Option<u64>,
    error: f32,
    paired_speed: Option<f32>,
    fine_ticks: u8,
    fine: bool,
}

impl Turning {
    #[cfg(test)]
    pub(super) fn snapshot(self) -> [u32; 6] {
        let frame = self.frame.unwrap_or(u64::MAX);
        [frame as u32, (frame >> 32) as u32, self.error.to_bits(), self.paired_speed.map_or(u32::MAX, f32::to_bits),
            self.fine_ticks.into(), self.fine.into()]
    }

    fn select_rate(&mut self, frame: u64, angle: f32, paired: bool) {
        if self.frame != Some(frame) {
            self.frame = Some(frame);
            self.error = angle;
            if paired && !self.fine && Self::sharp(angle) {
                self.fine = true;
                self.fine_ticks = 60;
                self.paired_speed = None;
            }
        }
        // A second turn held the high rate without restarting its quarter-second
        // minimum. In a normal-clock reversal the 60th tick fell inside the frame.
        if self.fine_ticks == 0 && !Self::sharp(self.error) { self.fine = false; }
    }

    pub fn paired_on_floor(&mut self, frame: u64, angle: f32) -> bool {
        self.select_rate(frame, angle, true);
        !self.fine
    }

    pub fn speed(&mut self, frame: u64, angle: f32, spin: f32, dt: f32, paired: bool, decay: [f32; 2]) -> f32 {
        self.select_rate(frame, angle, paired);
        let paired = paired && !self.fine;
        self.fine_ticks = self.fine_ticks.saturating_sub(1);
        if let Some(held) = self.paired_speed.take() && paired { return held; }
        let h = if paired { 2.0 * dt } else { dt };
        let speed = decay[usize::from(paired)] * spin + (800.0 * self.error - 100.0 * spin) * h;
        self.paired_speed = paired.then_some(speed);
        speed
    }

    pub fn reset(&mut self) { *self = Self::default(); }

    pub fn has_heading(&self) -> bool { self.frame.is_some() }

    pub fn can_skip_straight(&self) -> bool {
        !self.fine && self.fine_ticks == 0 && self.error == 0.0 && self.paired_speed.is_none_or(|v| v.to_bits() == 0)
    }

    pub fn skip_straight(&mut self, ticks: usize) {
        // A straight, upright rider still consumes its 120 Hz pair. Preserve the
        // phase so a direction change on the next frame sees the same held speed.
        if ticks % 2 == 1 { self.paired_speed = self.paired_speed.is_none().then_some(0.0); }
    }

    fn sharp(angle: f32) -> bool {
        // Both signs were paired through 121.75 degrees and single at 122 degrees.
        angle.abs() >= 122.0_f32.to_radians() - f32::EPSILON
    }
}

/// upright-response: both rigs corrected pitch and roll at 240 Hz. An 8-degree
/// pitch from rest gave -5.770809 rad/s on the floor and -4.663697 in freefall
/// after four ticks. In upright-diagonal, an isotropic rig spinning at 80 rad/s
/// about (X+Z)/sqrt(2) slowed to 13.28632 in four air ticks. The limit is on
/// angular acceleration magnitude. Truss trials measured the ground stiffness.
pub(super) fn upright_speed(tilt: Vec3, spin: Vec3, supported: bool, dt: f32, decay: f32) -> Vec3 {
    let stiffness = if supported { 7000.0 } else { 5000.0 };
    let spin = Vec3::new(spin.x, 0.0, spin.z);
    let acceleration = (tilt * stiffness - spin * 100.0).clamp_length_max(4000.0);
    spin * decay + acceleration * dt
}

/// slopes-steps: at 15, 30, 40 and 45 degrees the uphill speed along the surface
/// was WalkSpeed, leaving WalkSpeed * cos(incline) horizontally. The limit includes equality.
pub(super) fn walk_velocity(walk: WalkInput, speed: f32, normal: Vec3, slope_cos: f32) -> Vec3 {
    let flat = walk.scaled().with_y(0.0);
    if normal.y <= 0.0 || flat == Vec3::ZERO { return Vec3::ZERO; }
    if normal == Vec3::Y { return walk.velocity(speed).with_y(0.0); }
    let rise = -flat.dot(normal);
    if normal.y < slope_cos - f32::EPSILON && rise > 0.0 {
        // Remove the uphill component while preserving lateral movement.
        let across = Vec3::Y.cross(normal).normalize_or_zero();
        return across * flat.dot(across) * speed;
    }
    Vec3::new(flat.x, rise / normal.y, flat.z).normalize_or_zero() * (speed * flat.length().min(1.0))
}

/// The acceleration behind [`lowering_speed`].
pub(super) fn lowering_acceleration(error: f32, velocity: f32, target: f32, gravity: f32) -> f32 {
    spring_acceleration(error.max(-0.1 * target), velocity).min(-gravity)
}

/// The acceleration behind [`touchdown_speed`].
pub(super) fn touchdown_acceleration(error: f32, relative: f32) -> f32 {
    spring_acceleration(error, relative).max(-150.0 * relative)
}

/// NextGen support (L4-HUMANOID, Studio 0.749): the support is a force on the root, integrated with gravity in binary32
/// like the jump launch: `force = (a + g)·m`, `v += ((force - g·m)·h)·(1/m)`, with `a` the support's acceleration and
/// `m` the grouped mass. At rest it gives exactly 0 (measure-humanoid/standing-onset holds vy 0 through f31, and so do
/// game-moves/accessory-add and hipheight-change). From Studio's own frame-start states it reproduces standing-onset
/// r6-0.25's f33-f40 bit for bit on all four residues. r-engine's `v + a·h` misses f33, f37, f38 and f40 by 1-2 ulps.
pub(super) fn support_force_speed(acceleration: f32, v: f32, mass: f32, gravity: f32, h: f32) -> f32 {
    let force = (acceleration + gravity) * mass;
    v + ((force - gravity * mass) * h) * (1.0 / mass)
}

/// NextGen support over a 2-tick step (L4-HUMANOID, Studio 0.749): the mean of the two ticks' forces over both ticks,
/// the second tick's force taken at the speed one tick of [`support_force_speed`] gives:
/// `v + (((F1 + F2)·0.5 - g·m)·2h)·(1/m)`. Exact on standing-onset r6-0.25 f48-f53 (2+2 pairs once the edit hold ends)
/// and on walking-rate-endpoints r6-turn-1 f1-f2 at both residues (fit/tail5.cjs, fit/v14g.mjs). Updating the speed
/// tick by tick misses r1 f2 by 1 ulp and f48 and f50 of the tail.
pub(super) fn support_force_pair_speed(acceleration: impl Fn(f32) -> f32, v: f32, mass: f32, gravity: f32, h: f32) -> f32 {
    let first = (acceleration(v) + gravity) * mass;
    let middle = v + ((first - gravity * mass) * h) * (1.0 / mass);
    let second = (acceleration(middle) + gravity) * mass;
    v + (((first + second) * 0.5 - gravity * mass) * (2.0 * h)) * (1.0 / mass)
}

/// `R_ENGINE_HUMANOID_IDLE_PAIRS=0` leaves a NextGen rig whose state machine is off to its free assembly's rate (read once).
pub(super) fn idle_pairs_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_IDLE_PAIRS, &ON, |value| value != Some("0"))
}

/// `R_ENGINE_HUMANOID_RETURN=0` keeps NextGen's above-target support return behind the paired-translation tracker (read once).
pub(super) fn return_rule_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_RETURN, &ON, |value| value != Some("0"))
}

/// `R_ENGINE_HUMANOID_MOVER_ROOT=0` keeps a NextGen rig whose root a mover drives on pairs, its balance rows in the solve
/// (read once).
pub(super) fn mover_root_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_MOVER_ROOT, &ON, |value| value != Some("0"))
}

/// `R_ENGINE_HUMANOID_PAIRS=0` keeps every NextGen Humanoid rig at 240 Hz, as before L4-HUMANOID (read once).
pub(super) fn pairs_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_PAIRS, &ON, |value| value != Some("0"))
}

/// `R_ENGINE_HUMANOID_SUPPORT_FORCE=0` keeps the NextGen support as a solved row with r-engine's `v + a·h` target (read once).
pub(super) fn support_force_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_SUPPORT_FORCE, &ON, |value| value != Some("0"))
}

/// jump-arc and jump-gravity: the default power launches at 53, and height mode
/// follows sqrt(2gh). Gravity resumes on subsequent substeps.
pub(super) fn launch_speed(power_mode: bool, setting: f32, gravity: f32) -> f32 {
    if power_mode { setting.max(0.0) * 1.06 } else { (2.0 * gravity.max(0.0) * setting.max(0.0)).sqrt() }
}

/// NextGen jump launch (Studio 0.749, MEASURE-HUMANOID spec/humanoid-nextgen.md "Jump and landing"; HUMANOID-O):
/// one force tick in binary32, `rate = (J - v)/h`, `force = (rate + g)·m`, `v += ((force - g·m)·h)·(1/m)`,
/// with `v` the incoming vertical speed. When `J - v` still exceeds 0.000001 the force acts again on the
/// next fine tick. measure-humanoid/jump-arc at m 12.600000381: JumpPower 35/50 and JumpHeight 3/7.2 land
/// on J in one tick, JumpPower 70/90 and JumpHeight 5/12/20 fall 0.0000076 short and Studio's launch
/// frame ends one gravity tick higher (72.5650024 at 70); jump-gravity's 0.000104 incoming speed at
/// g 98.1 gives 52.9999924 then 52.9999962 (Studio 52.1824989 at the frame end). `mass` is the grouped sum
/// (`Step::grouped_mass`): the flat root-first 12.599998 inverts JumpPower 70 and JumpHeight 7.2. Returns the
/// speed after this tick and whether the force repeats.
pub(super) fn launch_tick(target: f32, v: f32, mass: f32, gravity: f32, h: f32) -> (f32, bool) {
    let rate = (target - v) / h;
    let force = (rate + gravity) * mass;
    let speed = v + ((force - gravity * mass) * h) * (1.0 / mass);
    (speed, target - speed > 0.000001)
}

/// `R_ENGINE_HUMANOID_O_STATES=0` turns off the NextGen state rules: no support in Freefall/GettingUp, limbs collide in
/// FallingDown/Physics/Swimming (read once).
pub(super) fn states_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_O_STATES, &ON, |value| value != Some("0"))
}

/// `R_ENGINE_HUMANOID_O_AIR=0` keeps the planar rows of the launch frame and the bounded air-brake row (read once).
pub(super) fn air_rule_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_O_AIR, &ON, |value| value != Some("0"))
}
/// `R_ENGINE_HUMANOID_O_BELT=0` lets the controller read an anchored floor's velocity at physics time (read once).
pub(super) fn belt_rule_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_O_BELT, &ON, |value| value != Some("0"))
}
/// `R_ENGINE_HUMANOID_O_WALK=0` keeps the bounded walking row on a floor with no other contact (read once).
pub(super) fn walk_rule_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_O_WALK, &ON, |value| value != Some("0"))
}

/// `R_ENGINE_HUMANOID_O_LAUNCH=0` keeps the one-tick launch that targets J exactly (read once).
pub(super) fn launch_force_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_O_LAUNCH, &ON, |value| value != Some("0"))
}

/// `R_ENGINE_HUMANOID_O_FREE_FLOOR=0` gives a free floor the NextGen Humanoid support's full reaction again (read once).
pub(super) fn free_floor_support_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_O_FREE_FLOOR, &ON, |value| value != Some("0"))
}

/// `R_ENGINE_HUMANOID_O_SENSE_FRAME=0` lets a limb freed in PreSimulation be a NextGen Humanoid's floor in that same frame (read once).
pub(super) fn sense_frame_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_O_SENSE_FRAME, &ON, |v| v != Some("0"))
}

/// `R_ENGINE_HUMANOID_O_CADENCE=0` lets every Humanoid step enter Climbing and keeps the sampler's upright gate (read once).
pub(super) fn climb_cadence_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_O_CADENCE, &ON, |v| v != Some("0"))
}

/// `R_ENGINE_HUMANOID_O_CADENCE_RESET=0` counts the cadence from the controller taking the rig only (read once).
pub(super) fn climb_cadence_reset_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_O_CADENCE_RESET, &ON, |v| v != Some("0"))
}

/// `R_ENGINE_HUMANOID_O_CADENCE_FIRST=0` makes a new rig wait for the cadence too (read once).
pub(super) fn climb_first_step_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_HUMANOID_O_CADENCE_FIRST, &ON, |v| v != Some("0"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nextgen_launch_repeats_its_force_when_binary32_leaves_it_short() {
        let (h, g, mass) = (1.0 / 240.0, 196.2_f32, 12.6_f32);
        // jump-arc JumpPower 70: two force ticks, then two gravity ticks end the frame at Studio's +72.5650024.
        let target = launch_speed(true, 70.0, g);
        let (first, again) = launch_tick(target, 0.0, mass, g, h);
        assert!(again && first == 74.19999);
        let (second, again) = launch_tick(target, first, mass, g, h);
        assert!(!again);
        assert_eq!(second - g * h - g * h, 72.565);
        // JumpPower 35 lands on its target in one tick; jump-gravity's +0.000104015242 stand falls one ulp short.
        assert!(!launch_tick(launch_speed(true, 35.0, g), 0.0, mass, g, h).1);
        assert_eq!(launch_tick(launch_speed(true, 50.0, g), 0.00010401524, mass, g, h), (52.999992, true));
    }

    #[test]
    fn nextgen_support_force_holds_rest_exactly_and_replays_the_standing_onset() {
        let (h, g, mass) = (1.0 / 240.0, 196.2_f32, 12.6_f32);
        assert_eq!(support_force_speed(spring_acceleration(0.0, 0.0), 0.0, mass, g, h).to_bits(), 0);
        // measure-humanoid/standing-onset r6-0.25 (Studio 0.749, every residue): from f32's end state, four 240 Hz ticks
        // toward the 35.25 target end f33 at 35.1566124 and +3.51760769; `v + a·h` gives +3.51760745.
        let (mut y, mut v) = (35.085_625_f32, 5.457_593_f32);
        for _ in 0..4 {
            v = support_force_speed(spring_acceleration(35.25 - y, v), v, mass, g, h);
            y += v * h;
        }
        assert_eq!((y, v), (35.156_612, 3.517_607_7));
    }

    #[test]
    fn nextgen_support_pairs_replay_the_settling_tail_and_the_newborn_catch() {
        let (h, g, mass) = (1.0 / 240.0, 196.2_f32, 12.6_f32);
        // standing-onset r6-0.25 (Studio 0.749): two 2-tick pairs from f47's state end f48 exactly.
        let (mut y, mut v) = (35.249_98_f32, 0.000_769_186_4_f32);
        for _ in 0..2 {
            let error = 35.25 - y;
            v = support_force_pair_speed(|v| spring_acceleration(error, v), v, mass, g, h);
            y += v * (2.0 * h);
        }
        assert_eq!((y, v), (35.249_99, 0.000_468_208_8));
        // walking-rate-endpoints r6-turn-1 r1: a lowering pair, then the pair where the support catches, end f2 exactly.
        let (mut y, mut v) = (3.033_083_4_f32, -4.519_998_6_f32);
        for _ in 0..2 {
            let error = 3.0 - y;
            let acceleration = |v| if error < 0.0 { lowering_acceleration(error, v, 3.0, g) } else { spring_acceleration(error, v) };
            v = support_force_pair_speed(acceleration, v, mass, g, h);
            y += v * (2.0 * h);
        }
        assert_eq!((y, v), (2.969_666_7, -1.455_005_2));
    }

    #[test]
    fn humanoid_touchdown_braking_matches_a_moving_jump_and_a_vertical_drop() {
        let h = 1.0 / 240.0;
        // Position intervals from the two fixed-client R15 jumps and a normal-server R6 drop.
        for (mut y, mut v, groups, expected_y, expected_v) in [
            (2.696144, -54.092525, &[2, 2][..], 2.6770744, 4.900694),
            (2.7087593, -47.783726, &[1, 1, 1, 1, 1][..], 2.6773338, 7.5979023),
        ] {
            for &n in groups {
                for _ in 0..n { v = touchdown_speed(3.0 - y, v, h); }
                y += n as f32 * h * v;
            }
            assert!((y - expected_y).abs() < 0.000005);
            assert!((v - expected_v).abs() < 0.0001);
        }
    }

    #[test]
    fn humanoid_straight_advance_preserves_the_next_turns_pair_phase() {
        let h = 1.0 / 240.0;
        let decay = [(-0.051295_f32 * h).exp(), (-0.051295_f32 * 2.0 * h).exp()];
        for leading in [1, 2] {
            for remaining in 1..=7 {
                let mut ordinary = Turning::default();
                let mut skipped = Turning::default();
                for t in [&mut ordinary, &mut skipped] {
                    for _ in 0..leading { assert_eq!(t.speed(1, 0.0, 0.0, h, true, decay), 0.0); }
                }
                assert!(skipped.can_skip_straight());
                skipped.skip_straight(remaining);
                for _ in 0..remaining { ordinary.speed(1, 0.0, 0.0, h, true, decay); }
                assert_eq!(skipped.speed(2, 1.0, 0.0, h, true, decay).to_bits(), ordinary.speed(2, 1.0, 0.0, h, true, decay).to_bits());
            }
        }
    }

    #[test]
    fn humanoid_motion_matches_the_measured_inputs_and_velocities() {
        assert_eq!(clearance(2.0, 1.0, [2.0, 3.0]), 5.0);
        assert_eq!(clearance(2.0, 1.0, [3.0, 2.0]), 5.0);
        assert_eq!(clearance(4.0, 2.0, [0.0; 2]), 4.0);
        let mut speed = Vec3::X * 16.0;
        for _ in 0..12 { speed = drive_speed(speed, Vec3::ZERO, AIR_ACCELERATION, 1.0 / 240.0); }
        assert!((speed.x - 8.849995).abs() < 0.00002);
        let n = Vec3::new(-0.5, 30_f32.to_radians().cos(), 0.0);
        let input = WalkInput { direction: Vec3::X, strength: 1.0 };
        let walk = walk_velocity(input, 16.0, n, n.y);
        assert!((walk.x - 13.8564).abs() < 0.0001 && (walk.y - 8.0).abs() < 0.0001);
        assert_eq!(walk_velocity(input, 16.0, n, 29_f32.to_radians().cos()), Vec3::ZERO);
        let h: f32 = 1.0 / 240.0;
        let decay = [(-0.051295 * h).exp(), (-0.051295 * 2.0 * h).exp()];
        let (mut yaw, mut spin) = (-std::f32::consts::FRAC_PI_2, 0.0);
        let mut turn = Turning::default();
        for _ in 0..4 {
            spin = turn.speed(33, yaw, spin, h, true, decay);
            yaw -= h * spin;
        }
        assert!((yaw + 1.3817564).abs() < 0.000001 && (spin + 12.21283).abs() < 0.00001);
        let (mut yaw, mut spin) = (std::f32::consts::PI, 0.0);
        turn.reset();
        for _ in 0..4 {
            spin = turn.speed(15, yaw, spin, h, true, decay);
            yaw -= h * spin;
        }
        assert!((spin - 22.21552).abs() < 0.00002);
        assert_eq!(turn.fine_ticks, 56);
        assert!((launch_speed(true, 50.0, 196.2) - 53.0).abs() < 0.00001);
        let mut y = 37.512_676;
        let mut v = 60.815_5;
        for _ in 0..4 {
            v = support_speed(39.0 - y, v, 1.0 / 240.0);
            y += v / 240.0;
        }
        assert!((y - 38.19865).abs() < 0.00001 && (v - 31.916824).abs() < 0.0001);
    }
}

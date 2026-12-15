//! Roblox's Next Generation Physics Solver (`Workspace.NextGenerationPhysicsSolver = Enabled`).
//!
//! Measured on Studio 0.749.0.7491426 with the pinned flag file bd28d8f7e943 from the engine's own solver trace
//! (`DFFlagDebugSimPrimalConvergenceLogging` and `...ObjectiveLogging`, which change no bit) and the
//! `tools/physics/scenarios/solver-probes` scenes; the tunables are the build's compiled values (`getfflag`).
//! Bodies, broadphase, narrowphase, events and publication are shared with the legacy solver. This module replaces the
//! island solve and the sleep rule. The dispatcher selects each island's clock.
//!
//! Each island step has two stages:
//! - the velocity stage minimises the backward-Euler objective `½ Σ m|v − ṽ|²` (ṽ = v₀ + g·dt) plus one augmented
//!   Lagrangian term per row, with `7·(240·dt)` dual iterations of one Newton step each and the rows linearised once
//!   at the start-of-step pose;
//! - the position stage moves poses, never velocities: one Newton step with `mass^0.3` weights toward each contact's
//!   `(depth − 0.05)·0.1` and each joint's error.
//!
//! The Newton systems are solved per body (one body), as a coupled pair (two) or by preconditioned conjugate residuals
//! over the whole island (three or more), as the trace names them.
mod float32;
mod linear;
mod sleep;
pub(super) use sleep::SleepChecks;
mod point;
#[cfg(test)]
mod tests;
mod distance;
mod trace;

use glam::{Mat3, Vec3};
use super::{Substep, body::{Bodies, BodyId}, collide::{Manifold, Shape}, contact::{Cache, Contacts, Impulse}, island::Islands, rows::{DistanceGeometry, Logged, Row},
    solver::SLOP};

/// `Workspace.NextGenerationPhysicsSolver = Default` selects the legacy solver until Roblox's rollout phase 2
/// (announcement, 2026-12-02: "Default = Disabled for now").
pub(super) const DEFAULT_IS_NEXTGEN: bool = false;

/// DebugSimPrimalDualIts: dual iterations per 1/240 s of step (the trace's budget is 7, 14, 28 at 240, 120, 60 Hz).
const DUAL_ITERATIONS: usize = 7;
/// DebugSimPrimalVelocityLinearIts and PositionLinearIts: the PCR cap per 1/240 s of step (never reached in the trace).
const LINEAR_ITERATIONS: usize = 30;
/// DebugSimPrimalToleranceInv 100 and DebugSimPrimalLinearSolveAbsTol 1000 (× 1e-6).
const LINEAR_RELATIVE: f64 = 0.01;
const LINEAR_ABSOLUTE: f64 = 0.001;
/// DebugSimPrimalPenalty: a contact's start penalty is `Penalty · F / 240²` per unit of velocity error, F the force it
/// carries (below), at least `PENALTY_FLOOR / 240²` and the point's effective mass.
const PENALTY: f64 = 750.0;
/// DebugSimPrimalPenaltyMin 1000: a contact's start penalty is at least 1000/240², whatever the body's mass. Studio's
/// trace of a 0.0028-mass cube leaving the floor the step after its impact (drop/block-flat-low, NEXTGEN-MEASURE s63)
/// has 1000.0004 on each of its four rows, against 750·|λ_prev| = 797 and 750·Mg = 412; density ×0.1 gives 1000.000
/// again and density ×10 gives 750·Mg = 4120. The cube's vy over the 28 AL iterations then ends at 3.4795518 (r-engine had
/// 3.2273576).
const PENALTY_FLOOR: f64 = 1000.0;
/// DebugSimPrimalPenaltyMax 1e9, a force, caps a contact twice. Its penalty term `Penalty · F` is clamped to it in
/// both stages, before the effective-mass floor. Its stored normal multiplier is clamped to it after every dual update,
/// so the impulse a contact carries into the next iteration and step is at most 1e9·dt, while the Newton step still
/// sees the unclamped force (Studio's trace flags that solve `at_global_cap=1`, drop/ball-scale-corner solve 350).
/// measure-contact/force-cap: balls created touching a floor with no gravity or bounce, masses 419 to 1.5e7 at 1 to
/// 55 stud/s. Both caps give Studio's first-frame velocities to 4 to 6 digits: 1.00500131 for the 419-mass ball at
/// 50 stud/s, −0.780315 for 1.5e6 at 55, −1.42625 for 2.3e6 at 50. Without them, every lane popped out at +0.30.
/// With the position stage capped too, every lane's position matches to 1.2e-7 over three frames; uncapped there,
/// the heavy lanes were up to 1.5e-4 off.
/// drop/ball-scale-corner LargeLow: a 200-stud ball hitting a floor corner at 55 stud/s still approaches at −12.64
/// after the impact (r-engine had +17.93).
const PENALTY_MAX: f64 = 1e9;
/// DebugSimPrimalPenaltyScaling 250: a joint or mover row's penalty is `PenaltyScaling · μ̄`, μ̄ its block's scalar
/// effective mass (NEXTGEN-MEASURE §13; Penalty and gravity had no effect).
const JOINT_PENALTY: f64 = 250.0;
/// DebugSimPrimalPenaltyAngular 1000 (Studio 0.749's compiled value, beside DebugSimPrimalPenalty 750): an angular joint
/// row's lagged penalty is `PenaltyAngular · |λ_prev| / 240²`, a linear row's `Penalty · |λ_prev| / 240²`. On
/// vehicles/sprung-buggy's first lagged solve (Studio AL before 5658, r-engine 4670) the prismatic lock's and the hinge motor's
/// angular rows at 1000 bring the first three iterates' logged terms from 12.9% to 2.0% rms of Studio's. The other
/// angular flags of 0.749: PenaltyMinAngular 1000 and PenaltyMaxAngular 1e9 equal their linear siblings (r-engine's joint rows
/// take neither; contacts have no angular rows), and FixedPenaltyAngular 1e6 (Linear 1e5) belongs to a fixed-penalty
/// mode r-engine does not model. PenaltyScaling has no angular sibling: angular rows keep the 250·μ̄ floor, which no
/// angular-only case has measured. Open, apart from this rule: the remaining 2.0% on that sprung-buggy solve, and
/// fuzz-reduce-c1/r1337-nocontact's velocity-stage start from Studio's second solve on (al_start feasibility 0.0256
/// against r-engine's 0.0017, converged inertial term 4.066 against 4.333, before any angular row is lag-raised), which a
/// stiffer angular penalty only hides.
const PENALTY_ANGULAR: f64 = 1000.0;

/// R_ENGINE_PENALTY_ANGULAR=0: an angular joint row's lagged penalty uses Penalty (750), as a linear row's does.
fn penalty_angular() -> f64 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if crate::env_track::cached(crate::env_track::Key::R_ENGINE_PENALTY_ANGULAR, &ON, |v| v != Some("0")) { PENALTY_ANGULAR } else { PENALTY }
}
/// The dual iterate a slack contact normal leaves the velocity stage's Newton matrix at, when gravity carries its body
/// apart and the float32 free velocity overshoots the exact one: fl32(c0 + fl32(g·dt)) > c0 + g·dt, c0 the start
/// separation speed. Otherwise it keeps its penalty for every iterate (ties included: a touching rest, c0 = 0, stays).
/// Fitted on 399 of 399 solves of measure-contact/slack-sweep-* at 240 Hz (separation speeds 0 to 272, mass 8 and 16,
/// depths 0.002 to 0.2) and 4 of 4 at 60 Hz: it gives the binade bands (240 Hz: [16,32) and [64,128) stay, [32,64)
/// and [128,256) leave) and the mixed lanes at their edges (15.205 stays, 15.235 leaves; 31.194 leaves, 31.198 stays).
/// A staying row slows the fall: 0.395 stud/s of a 240 Hz step's 0.8175 reach the body, 0.8175·(1 − 0.910034⁷).
/// The test reads the float32 free velocity's gain along the normal against the whole gravity step |g|·dt, so a normal
/// tilted by θ falls short by |g|·dt·(1 − cos θ): at 0.05° a 40 stud/s row still leaves and a 10 stud/s one stays, and
/// from 0.5° to 85° every row stays, with or without friction, while a level row leaves by the same test under a
/// sideways slide (measure-contact/slack-sweep-tilt, -tilt2, -tilt3: 80 of 80 traced solves). A wall's row gains
/// nothing along its normal and never leaves. The comparison is f64 on float32 inputs: ṽ − v0 per axis is exact in f64
/// and |g|·dt is scaled by the float32 normal's |j|; float32 arithmetic would lose the 0.05° lanes, which sit 2e-7 to
/// 7e-7 from the line. Contact normals between one free body and a fixed one only: joint and limit rows and a pair of
/// free bodies keep every iterate (no traced lane shows two free bodies leaving).
const SLACK_EXIT_ITERATE: usize = 2;
/// `R_ENGINE_SLACK_EXIT=0` keeps every slack row for all iterates, as before the exit rule.
fn slack_exit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_SLACK_EXIT, &ON, |v| v.is_none_or(|v| v != "0"))
}
/// `R_ENGINE_NEXTGEN_RAIL_CURVATURE=0` leaves a rail's curvature out of the position stage (`rail_curvature`).
fn rail_curvature_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_NEXTGEN_RAIL_CURVATURE, &ON, |v| v.is_none_or(|v| v != "0"))
}
/// `R_ENGINE_POSITION_FRICTION=0` leaves a contact's friction rows out of the position stage, as before FRICTION-O's rule.
fn position_friction() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached_os(crate::env_track::Key::R_ENGINE_POSITION_FRICTION, &ON, |v| v.is_none_or(|v| v != "0"))
}
/// DebugSimPrimalCollisionVelStageMinComplianceE7 10010: contact compliance per unit of the point's inverse effective
/// mass. A body resting on a support then sinks at `c/(1+c) · g·dt` (0.003273 stud/s at 60 Hz, solver-probes/rest-creep).
const CONTACT_COMPLIANCE: f64 = 1.001e-3;
/// DebugSimPrimalCollisionPosStageMinComplianceE7 526316: the position stage's contact compliance.
const CONTACT_POSITION_COMPLIANCE: f64 = 0.0526316;
/// DebugSimPrimalVel/PosStageMinComplianceE7 1 in the flag file: joint compliance.
const JOINT_COMPLIANCE: f64 = 1e-7;
/// Penetration up to 0.05 stud is left alone; beyond it each step targets PrimalCollisionPenetrationResolutionDamping
/// 10 % of the excess (solver-probes/penetration, spec §5.4).
const ALLOWANCE: f64 = 0.05;
const RESOLUTION: f64 = 0.1;
/// The contact allowance's shrink per stud/s of slip and its floor (0.0025 stud of clearance). The floor holds against
/// the overlap at the start of the step: Roblox's trace of a 3x1x2 box written to 30 stud/s gave -0.0025262 at 60 Hz
/// and at 240 Hz alike (shares 0.95025 to 0.95029, residuals under 1e-8 stud), and the 240 Hz slide-plastic takes need
/// -0.0025265 (FRICTION-O). The earlier -0.002472 was fitted to the overlap after the velocity stage's creep. The last
/// digits come from Studio's own position shift (maxCorr plus its final constitutive residual) at r-engine's depth on the first
/// sliding solve: friction/weights-equal and slide-plastic at residues 0 and 3, 60 and 240 Hz, imply -0.0025263177 to
/// 1.2e-10 (FRICTION-O L5). -0.0025262 tipped py's float32 write-back by one ulp there. That fit holds with the split pose
/// step only: with the single add (`R_ENGINE_POSE_SPLIT=0`) -0.0025263177 moves friction/weights-body-zero and weights-both-zero
/// from f11 to f7, so the kill switch restores -0.0025262 as well.
const SLIDE_ALLOWANCE: f64 = 0.0026264;
fn slide_allowance_floor() -> f64 {
    if super::body::split_pose_on() { -0.0025263177 } else { -0.0025262 }
}
/// A rolling contact (slip under 1 stud/s on this step and its last) shrinks its allowance by spin against
/// |g| + 0.1 (FRICTION-O fo-spin/zerog and fo-spin/lowg: 0.1 at zero gravity, 0.30 at gravity 0.2).
const ROLL_SLIP: f64 = 1.0;
const ROLL_WEIGHT: f64 = 0.1;
/// A joint's position error is corrected at most 0.3 stud per step (solver-probes/joint-offset).
const JOINT_STEP: f64 = 0.3;
/// Position-stage weights: `m^0.3` for translation (spec §5.4, measured from `inertial_term_after` for masses 0.8 to
/// 80, and the 8:1 and 100:1 joint splits). Rotation uses the same factor times the inertia per unit mass, scaled
/// by 20: that gives the face-down cube's measured compliance scale 1.1501 against the ball's 1 (inferred).
const POSITION_EXPONENT: f64 = 0.3;
const POSITION_ANGULAR: f64 = 20.0;
/// Restitution applies to start-of-step approaches of at least 1 stud/s (NEXTGEN-MEASURE §13: 0.995 gives no bounce,
/// 1.0 bounces by the rule).
const BOUNCE_FLOOR: f32 = 1.0;
/// How far apart a held contact's surfaces may be and keep its rows. Studio 0.749 (measure-contact/lift-margin3 to 5): a
/// sleeping 2-stud block set straight up off the floor it rested on keeps its rows at 0, 5e-7, 2e-6, 2.5e-6, 3e-6 and 3.5e-6,
/// and loses them at 4e-6, 5e-6, 6e-6, 7e-6, 8e-6 and above, falling a 240 Hz tick first. Float32's 1 + 3.5e-6 and 1 + 4e-6
/// put the bound between gaps of 3.46e-6 and 4.05e-6. Awake, the same lift loses them at any gap, 0 included, and a new
/// contact gets no margin (`first_contact_tolerance`). r-engine drops a sleeping body's pairs, so the margin applies on the
/// first contact pass after such a write (`Contacts::held`), to new and kept pairs alike.
const HELD_MARGIN: f32 = 3.8e-6;
/// The fine step: penalties are per 1/240 s².
const FINE: f64 = 240.0;
const FIXED: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Normal,
    Tangent,
    TangentSecond,
    Bounded,
    /// An implicit force (`Row::force`): impulse −(alpha + k·(J v − target)) capped at `hi`, no multiplier.
    Force,
    /// A fixed impulse (`min_impulse == max_impulse`), applied as an external impulse.
    Prescribed,
}

#[derive(Clone, Copy)]
struct Eq {
    body: [u32; 2],
    local: [u32; 2],
    j: [[f64; 6]; 2],
    target: f64,
    lo: f64,
    hi: f64,
    alpha: f64,
    rho: f64,
    k: f64,
    mu: f64,
    kind: Kind,
    friction: f64,
    /// Mass the penalty is scaled by: the dynamic end's, the lighter of two (NEXTGEN-MEASURE round 2).
    mass: f64,
    /// Force the contact carried at the end of the previous step (the patent's lagged force), zero when new.
    lagged: f64,
    /// Force the contact's start penalty is scaled by in the velocity stage, which the position stage reuses.
    force: f64,
    /// Position-stage displacement along the row, zero for none.
    shift: f64,
    /// A contact normal's shift as Studio forms it in float32, `f32(f32(depth − allowance)·0.1)`, for the float32
    /// position stage; 0 where `shift` isn't that alone.
    shift32: f32,
    /// The row's error was clamped to its source's position cap (a RodConstraint's 72·dt).
    capped: bool,
    angular: bool,
    joint: bool,
    /// The pivot's velocity Jacobian is rebuilt at each iterate.
    curved: bool,
    /// The first point row of a NextGen pin (`Row::pivot_start` with an error): its two-body island takes Direct_TwoBody's
    /// pin form (`direct_two_body`).
    pin: bool,
    /// No joint compliance in either stage (`Row::rigid`).
    rigid: bool,
    /// The row source's owner and block, for joint penalty blocks.
    owner: Option<crate::InstanceId>,
    block: u16,
    /// PenaltyScaling of a joint block in the velocity and position stages (250 and 250, or 20 and 2 for a rope).
    scale: f64,
    position_scale: f64,
    /// A joint row with a position error (even zero): it stays in the position stage so its block keeps its shape.
    positional: bool,
    /// Inverse effective mass of the row's unsolved dynamic ends (a sleeping support), for contact compliance.
    boundary: f64,
    /// The contact normal's inverse boundary mass in the position stage.
    boundary_pose: f64,
    /// −1 for a row authored with bounds [−∞, 0], solved flipped as a one-sided row; its impulse is written back negated.
    sign: f64,
    /// `Row::position_arm`: each end's arm to the point its position-stage point block moves.
    arm: Option<[[f64; 3]; 2]>,
    /// `Row::position_span`: a distance row's span from end 0's point to end 1's.
    span: Option<[f64; 3]>,
    /// `Row::position_rail`: a rail row, its normal on end 0 and its point at end 1's attachment (`arm`).
    rail: bool,
    write: Write,
    /// Validated width of a velocity impulse disk or ball, stored on its first equation.
    magnitude_axes: u8,
    active: bool,
    /// A slack contact normal that leaves the velocity stage at `SLACK_EXIT_ITERATE` if it is still slack there.
    exits: bool,
    /// Out of the velocity stage's Newton matrix: no force and no weight.
    left: bool,
    p: f64,
    h: [f64; 3],
    /// `Row::logged`: how Studio's trace counts the row and whether its AL term logs it.
    logged: Logged,
    /// `Row::soft`: a soft row's compliance per unit of its inverse effective mass, zero for any other row.
    soft: f64,
}

impl Eq {
    /// A joint row's compliance on its block's mass `mass`, or on its own inverse mass `w` without one: the flag's 1e-7,
    /// zero for a rigid row. Both stages read it here so neither can drop the rigid case.
    fn joint_compliance(&self, mass: f64, w: f64) -> f64 {
        if self.rigid { 0.0 } else if mass > 0.0 { JOINT_COMPLIANCE / mass } else { JOINT_COMPLIANCE * w }
    }

    /// A joint row's starting multiplier, the one warm rule: zero unless its row carries its last force over. A
    /// `Row::warm` row (a pivot's point rows, a ControllerManager's rows) starts at the impulse its emitter rescaled to the
    /// step, signed as solved and inside its bounds; a `Row::warm_start_normal` row solved as a normal (a taut rope, a
    /// torsion spring's stop) at its lagged force over the step `h`, at most its bound. Seed a joint row through these
    /// flags, never by writing `mu` anywhere else.
    fn warm_start(&self, row: &Row, h: f64) -> f64 {
        if matches!(self.kind, Kind::Force | Kind::Prescribed) { 0.0 }
        else if row.warm { (self.sign * f64::from(row.impulse)).clamp(self.lo, self.hi) }
        else if row.warm_start_normal && self.kind == Kind::Normal && self.sign > 0.0 { (self.lagged * h).min(self.hi) }
        else { 0.0 }
    }
}

#[derive(Clone, Copy)]
enum Write { None, Point { pair: u32, point: u8, t1: Vec3, t2: Vec3 }, Row(u32), Distance { row: u32, geometry: usize } }

/// The island's Hessian as 6x6 blocks: one per body and one per pair of bodies a row couples.
#[derive(Default)]
struct Blocks {
    diag: Vec<[f64; 36]>,
    off: Vec<[f64; 36]>,
    /// The Hessian with every row at its nominal weight (contacts active and sticking, joints inside their bounds),
    /// built once per step: each Newton step adds only the rows whose weight differs from it.
    base_diag: Vec<[f64; 36]>,
    base_off: Vec<[f64; 36]>,
    pairs: Vec<(u32, u32)>,
    eq_block: Vec<u32>,
    keys: Vec<(u64, u32)>,
}

#[inline]
fn outer(block: &mut [f64; 36], weight: f64, a: &[f64; 6], b: &[f64; 6]) {
    for r in 0..6 {
        let x = weight * a[r];
        if x == 0.0 { continue; }
        for c in 0..6 { block[6 * r + c] += x * b[c]; }
    }
}

impl Blocks {
    /// The coupled pairs of the rows, fixed for the step.
    fn structure(&mut self, eqs: &[Eq]) {
        self.keys.clear();
        self.eq_block.clear();
        self.eq_block.resize(eqs.len(), FIXED);
        for (e, eq) in eqs.iter().enumerate() {
            let [a, b] = eq.local;
            if a != FIXED && b != FIXED && a != b {
                self.keys.push(((u64::from(a.min(b)) << 32) | u64::from(a.max(b)), e as u32));
            }
        }
        self.keys.sort_unstable();
        self.pairs.clear();
        let mut last = u64::MAX;
        for &(key, e) in &self.keys {
            if key != last {
                self.pairs.push(((key >> 32) as u32, key as u32));
                last = key;
            }
            self.eq_block[e as usize] = (self.pairs.len() - 1) as u32;
        }
        self.off.resize(self.pairs.len(), [0.0; 36]);
    }

    /// Add `weight · Jxᵀ Jy` of two rows sharing their ends into the blocks.
    fn add(&mut self, block: u32, x: &Eq, y: &Eq, weight: f64) {
        for side in 0..2 {
            let l = x.local[side];
            if l != FIXED { outer(&mut self.diag[l as usize], weight, &x.j[side], &y.j[side]); }
        }
        if block != FIXED {
            let (lo, hi) = if x.local[0] < x.local[1] { (0, 1) } else { (1, 0) };
            outer(&mut self.off[block as usize], weight, &x.j[lo], &y.j[hi]);
        }
    }

    /// Add a row's per-end-pair blocks (`sums[a][b]`, see distance::Tension), as `add` would its outer products.
    fn add_sums(&mut self, block: u32, x: &Eq, sums: &[[[f64; 36]; 2]; 2]) {
        let add = |cells: &mut [f64; 36], sum: &[f64; 36]| for (cell, s) in cells.iter_mut().zip(sum) { *cell += s; };
        for (side, &l) in x.local.iter().enumerate() {
            if l != FIXED { add(&mut self.diag[l as usize], &sums[side][side]); }
        }
        if block != FIXED {
            let (lo, hi) = if x.local[0] < x.local[1] { (0, 1) } else { (1, 0) };
            add(&mut self.off[block as usize], &sums[lo][hi]);
        }
    }

    /// The nominal weights of a row (or of a tangent pair, on its first row: each tangent row at its own stiffness).
    fn nominal(eqs: &[Eq], e: usize) -> [f64; 3] {
        let eq = &eqs[e];
        if eq.curved || matches!(eq.write, Write::Distance { .. }) { return [0.0; 3]; }
        match eq.kind {
            Kind::Tangent => [eq.k, 0.0, eqs[e + 1].k],
            Kind::TangentSecond => [0.0; 3],
            Kind::Normal | Kind::Bounded | Kind::Force => [eq.k, 0.0, 0.0],
            Kind::Prescribed => [0.0; 3],
        }
    }

    /// Build the nominal Hessian of the step's rows (their penalties are fixed for the step).
    fn prepare(&mut self, local: &Local, eqs: &[Eq], n: usize) {
        self.assemble_with(local, eqs, n, Self::nominal);
        std::mem::swap(&mut self.diag, &mut self.base_diag);
        std::mem::swap(&mut self.off, &mut self.base_off);
    }

    /// The Hessian at the rows' current weights: the nominal one plus each deviating row's difference.
    fn assemble(&mut self, _local: &Local, eqs: &[Eq], _n: usize) {
        self.diag.clone_from(&self.base_diag);
        self.off.clone_from(&self.base_off);
        let mut e = 0;
        while e < eqs.len() {
            let eq = &eqs[e];
            let nominal = Self::nominal(eqs, e);
            let h = [eq.h[0] - nominal[0], eq.h[1] - nominal[1], eq.h[2] - nominal[2]];
            if eq.kind == Kind::Tangent {
                if h != [0.0; 3] {
                    let (a, b) = (&eqs[e], &eqs[e + 1]);
                    let block = self.eq_block[e];
                    if h[0] != 0.0 { self.add(block, a, a, h[0]); }
                    if h[1] != 0.0 { self.add(block, a, b, h[1]); self.add(block, b, a, h[1]); }
                    if h[2] != 0.0 { self.add(block, b, b, h[2]); }
                }
                e += 2;
                continue;
            }
            if h[0] != 0.0 { self.add(self.eq_block[e], eq, eq, h[0]); }
            e += 1;
        }
    }

    fn assemble_with(&mut self, local: &Local, eqs: &[Eq], n: usize, weight: impl Fn(&[Eq], usize) -> [f64; 3]) {
        self.diag.clear();
        for l in 0..n {
            let mut block = [0.0; 36];
            for c in 0..3 { block[7 * c] = local.m[l]; }
            let i = &local.inertia[l];
            for r in 0..3 { for c in 0..3 { block[6 * (3 + r) + 3 + c] = i[c * 3 + r]; } }
            self.diag.push(block);
        }
        for block in &mut self.off { *block = [0.0; 36]; }
        let mut e = 0;
        while e < eqs.len() {
            let eq = &eqs[e];
            if eq.kind == Kind::Tangent {
                let h = weight(eqs, e);
                if h != [0.0; 3] {
                    let (a, b) = (&eqs[e], &eqs[e + 1]);
                    let block = self.eq_block[e];
                    self.add(block, a, a, h[0]);
                    if h[1] != 0.0 { self.add(block, a, b, h[1]); self.add(block, b, a, h[1]); }
                    self.add(block, b, b, h[2]);
                }
                e += 2;
                continue;
            }
            let h = weight(eqs, e);
            if h[0] != 0.0 { self.add(self.eq_block[e], eq, eq, h[0]); }
            e += 1;
        }
    }

    fn product(&self, n: usize, x: &[f64], y: &mut [f64]) {
        for l in 0..n {
            let block = &self.diag[l];
            for r in 0..6 {
                let mut s = 0.0;
                for c in 0..6 { s += block[6 * r + c] * x[6 * l + c]; }
                y[6 * l + r] = s;
            }
        }
        for (k, &(lo, hi)) in self.pairs.iter().enumerate() {
            let block = &self.off[k];
            let (lo, hi) = (6 * lo as usize, 6 * hi as usize);
            for r in 0..6 {
                let mut s = 0.0;
                for c in 0..6 { s += block[6 * r + c] * x[hi + c]; }
                y[lo + r] += s;
            }
            for c in 0..6 {
                let mut s = 0.0;
                for r in 0..6 { s += block[6 * r + c] * x[lo + r]; }
                y[hi + c] += s;
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Island { bodies: (u32, u32), eqs: (u32, u32), stride: usize, solve: usize, index: u32, has_pivot: bool }

#[derive(Default)]
struct Local {
    id: Vec<BodyId>,
    m: Vec<f64>,
    inv_m: Vec<f64>,
    inertia: Vec<[f64; 9]>,
    inv_inertia: Vec<[f64; 9]>,
    vt: Vec<[f64; 6]>,
    v: Vec<[f64; 6]>,
    v0: Vec<[f64; 6]>,
}

impl Local {
    fn clear(&mut self) {
        self.id.clear(); self.m.clear(); self.inv_m.clear(); self.inertia.clear(); self.inv_inertia.clear();
        self.vt.clear(); self.v.clear(); self.v0.clear();
    }
}

#[derive(Default)]
pub(super) struct NextGen {
    eqs: Vec<Eq>,
    /// Bodies whose `unfolded` velocity this step recorded, cleared at the next step.
    folded: Vec<BodyId>,
    sorted: Vec<Eq>,
    slot: Vec<u32>,
    parent: Vec<u32>,
    members: Vec<BodyId>,
    islands: Vec<Island>,
    groups: super::island::SolveGroups,
    order: Vec<u32>,
    member_island: Vec<u32>,
    member_local: Vec<u32>,
    sorted_members: Vec<BodyId>,
    counts: Vec<u32>,
    local: Local,
    pivots: Vec<point::Pivot>,
    distances: Vec<distance::ActiveDistance>,
    grad: Vec<f64>,
    delta: Vec<f64>,
    dense: Vec<f64>,
    diag: Vec<f64>,
    pcr: linear::Pcr,
    blocks: Blocks,
    /// The float32 path's row forces for the contact cache (`float32`, measurement switch).
    forces32: Vec<f32>,
    /// The float32 path's rows per solved body (`float32::split`).
    rows32: Vec<Vec<usize>>,
    /// The float32 path's recorded iterates per solved body, for the solver trace (`float32::Iterate`).
    iterates32: Vec<Vec<float32::Iterate>>,
    pub frame: u64,
    /// The frame's first fine step, and the current step's offset from it: the solver trace's clock for free flight.
    pub frame_first: usize,
    substep: usize,
    /// The world's creation phase (R_ENGINE_PHYSICS_WORLD_PHASE), recorded in the trace.
    pub world_phase: u8,
    solves: u64,
    trace: Option<trace::Trace>,
    /// R_ENGINE_COLD_CONTACT=0 (kill switch): a cold contact's start force keeps the older sum m·g + m_eff·v/dt instead of
    /// Studio's cold-contact law. False by default, so a default solver runs the law.
    cold_sum: bool,
    /// R_ENGINE_ROLL_ALLOWANCE=0 (kill switch): a rolling contact keeps the plain overlap allowance instead of shrinking it by
    /// its spin. False by default.
    roll_plain: bool,
    /// R_ENGINE_NEXTGEN_FRICTION_BASIS=0 (kill switch): a contact's friction tangents take glam's basis on its unit normal, as
    /// before, instead of Studio's (`friction_basis`). False by default.
    glam_basis: bool,
    /// R_ENGINE_WARM_TANGENT_RHO=0 (kill switch): a warm contact's tangents take its normal's ρ instead of one sized by their
    /// own lagged friction force (share_tangent_penalties). False by default.
    warm_tangent_shared: bool,
    /// R_ENGINE_COLD_TANGENT_CAP=0 (kill switch): a cold contact's tangent penalty Penalty·m·|g| is not capped at PenaltyMax
    /// (share_tangent_penalties). False by default.
    cold_tangent_uncapped: bool,
    /// R_ENGINE_BALL_CONTACT_CARRY=0 (kill switch): a ball pair's point keeps its carried impulse only when the cache matches
    /// its feature or anchors, as before, instead of across a feature change (`carry_ball_point`). False by default.
    ball_feature_strict: bool,
    /// R_ENGINE_TANGENT_BASIS_CARRY=0 (kill switch): a warm point's tangent rows start from its carried world-space friction
    /// force projected on this step's basis, as before, instead of from the components it had in its last basis.
    /// False by default.
    tangent_world_carry: bool,
}

/// Admits each waiting box–box pair (`out` index, ends) with a seeded end, and seeds both its ends, until a pass seeds
/// nothing new: the pairs admitted are those joined to a seed through waiting pairs, whatever their order. Admission
/// only turns a pair on, and a pass that seeds a new body admitted a new pair, so at most `waiting.len()` passes change
/// anything and the next one ends the loop; the cap of `waiting.len() + 1` passes is that bound made explicit. Returns
/// the passes run.
fn seed_waiting(waiting: &[(usize, [BodyId; 2])], seeded: &mut [bool], out: &mut [Option<bool>]) -> usize {
    let cap = waiting.len() + 1;
    for pass in 1..=cap {
        let mut changed = false;
        for &(index, ends) in waiting {
            if out[index] == Some(true) || !(seeded[ends[0]] || seeded[ends[1]]) { continue; }
            out[index] = Some(true);
            for id in ends { changed |= !std::mem::replace(&mut seeded[id], true); }
        }
        if !changed { return pass; }
    }
    cap
}

fn mat(m: Mat3) -> [f64; 9] {
    let c = m.to_cols_array();
    std::array::from_fn(|i| f64::from(c[i]))
}

/// R_ENGINE_SOLVED_FORCES=1: a mover force is a Prescribed row inside the solve, as before forces joined ṽ (see `Row::applied`).
fn solved_forces() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_SOLVED_FORCES, &ON, |value| value == Some("1"))
}

/// R_ENGINE_FORCE_FLAT=0: a saturated force row keeps the curvature k·MaxForce/|f| and settles on the interior force, as
/// before the flat rule (see Kind::Force in NextGen::evaluate).
fn force_flat_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_FORCE_FLAT, &OFF, |v| v == Some("0"))
}

#[inline]
fn mul3(m: &[f64; 9], v: [f64; 3]) -> [f64; 3] {
    // Column-major, as glam stores it.
    [m[0] * v[0] + m[3] * v[1] + m[6] * v[2], m[1] * v[0] + m[4] * v[1] + m[7] * v[2], m[2] * v[0] + m[5] * v[1] + m[8] * v[2]]
}

#[inline]
fn row6(linear: Vec3, angular: Vec3) -> [f64; 6] {
    [linear.x, linear.y, linear.z, angular.x, angular.y, angular.z].map(f64::from)
}

#[inline]
fn dot6(a: &[f64; 6], b: &[f64; 6]) -> f64 { a.iter().zip(b).map(|(x, y)| x * y).sum() }

/// Whether a pin's two-body island takes Studio's pin form of Direct_TwoBody (`direct_two_body` with `pin`): attachment 1's
/// body eliminated first, reciprocal pivots, velocity units and the pin penalty chain (`pin_penalty`). R_ENGINE_PIN_D2B=0
/// keeps every two-body island on the plane and rod form.
fn pin_d2b() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_PIN_D2B, &ON, |v| v != Some("0"))
}

/// Whether a pin's Direct_TwoBody eliminates the body Studio numbers first in the island (body::Rank). R_ENGINE_TWO_BODY_ORDER=0
/// eliminates attachment 1's body first, as before.
fn two_body_order() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_TWO_BODY_ORDER, &ON, |v| v != Some("0"))
}

/// R_ENGINE_TWO_BODY_PLANE=1: the plane form eliminates the body Studio numbers last, not attachment 0's. Studio's plane island
/// numbers its bodies like a pin's, and on measure-constraints/plane-offset-clock's free pair (equal parts, attachment 0's
/// made first) it eliminates the last. Where the two rules part (zz-probe/pin-order-size pbig1, pbig2, plate) r-engine's plane
/// form is a few dozen ulps off Studio either way, so the default stays with attachment 0.
fn plane_by_rank() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_TWO_BODY_PLANE, &ON, |v| v == Some("1"))
}

/// R_ENGINE_CONTROLLER_DISC_F32=0: a ControllerManager walk's friction disc is μ·p_n in float64, as before Studio's float32
/// stand force (see Kind::Tangent in NextGen::evaluate).
fn controller_disc_f32() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_CONTROLLER_DISC_F32, &ON, |v| v != Some("0"))
}

/// Studio's float32 penalty chain for a pin's Direct_TwoBody, as [K, ρh, sc], for a row of PenaltyScaling `scale` on a
/// block of mean mass `block` at the step `dt` (CONSTRAINTS-A-O, zz-probe/pin-gap-lanes and pin-fixed-arm: the
/// worst body's exact u at 26 first solves). P = scale·μ̄, ρ = (P/h²)/(N²·h²) with N the step rate (240 or 60),
/// α = (1e-7·h²)/μ̄, sc = 1/(1 + ρα), K = ρ·(sc·h²); ρh = (P·N)/(N²·h²) sizes the right-hand side h·((ρh·t)·sc). K sits
/// 2.07e-7 relative under 1/(1/P + 1e-7/μ̄) because N²·h² rounds above 1 in float32. A rigid row has no compliance.
fn pin_penalty(scale: f32, block: f32, rigid: bool, dt: f64) -> [f32; 3] {
    let h = dt as f32;
    let h2 = h * h;
    let rate = (1.0 / dt).round() as f32;
    let unit = (rate * rate) * h2;
    let p = scale * block;
    let rho = (p / h2) / unit;
    let alpha = if rigid { 0.0 } else { ((JOINT_COMPLIANCE * f64::from(h2)) as f32) / block };
    let sc = 1.0 / (1.0 + rho * alpha);
    [rho * (sc * h2), (p * rate) / unit, sc]
}

/// Whether a solve starts without the frame's script impulses: its v0, and the start velocity that sizes the slide
/// allowance, the approach and the restitution target, leave out what ApplyImpulse or ApplyAngularImpulse added. That
/// is Studio's start (FRICTION-O t12-t16 on resting bodies; t27: the first solve of two blocks unanchored and kicked
/// apart in one frame logs 1/2 m |v~|^2 = 3066.57 for both, so v0 = 0). Off by default because r-engine's solve does not yet
/// release such a pair: Studio's dual rounds leave every row inactive by the third, r-engine's keep the normal rows pushing
/// with zero multipliers, and the friction between the blocks turns half of each launch into spin
/// (far-origin/cutscene-props-50k, Debris4 at f10: vx 14.6 and 7.2 rad/s, Studio 30.0 and none). `Assembly::unkicked`
/// is recorded either way, because the damp-then-add of an angular impulse reads its written spin.
/// R_ENGINE_UNKICKED_START=1 turns the rule on.
/// Box on box's strict first contact and per-solve overlap test (`NextGen::box_rows_need_overlap`), on C7's framed depth.
/// R_ENGINE_BOX_OVERLAP=0 gives C7 as landed: `box_admission`'s closing and seed waiting for new pairs, then kept rows. The
/// 1e-4 first-contact tolerance comes back only with C7 off too.
fn box_overlap_rule() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_BOX_OVERLAP, &ON, |value| value != Some("0"))
}

fn unkicked_start() -> bool {
    #[cfg(test)]
    if let Some(on) = UNKICKED_START.with(std::cell::Cell::get) { return on; }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_UNKICKED_START, &ON, |value| value == Some("1"))
}

#[cfg(test)]
thread_local! {
    /// A test's choice of [`unkicked_start`] on its thread, over the environment.
    static UNKICKED_START: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

impl NextGen {
    pub fn new() -> Self {
        Self { trace: trace::Trace::from_environment(), cold_sum: crate::env_track::var(crate::env_track::Key::R_ENGINE_COLD_CONTACT).as_deref() == Some("0"),
            glam_basis: crate::env_track::var(crate::env_track::Key::R_ENGINE_NEXTGEN_FRICTION_BASIS).as_deref() == Some("0"),
            roll_plain: crate::env_track::var(crate::env_track::Key::R_ENGINE_ROLL_ALLOWANCE).as_deref() == Some("0"),
            warm_tangent_shared: crate::env_track::var(crate::env_track::Key::R_ENGINE_WARM_TANGENT_RHO).as_deref() == Some("0"),
            cold_tangent_uncapped: crate::env_track::var(crate::env_track::Key::R_ENGINE_COLD_TANGENT_CAP).as_deref() == Some("0"),
            ball_feature_strict: crate::env_track::var(crate::env_track::Key::R_ENGINE_BALL_CONTACT_CARRY).as_deref() == Some("0"),
            tangent_world_carry: crate::env_track::var(crate::env_track::Key::R_ENGINE_TANGENT_BASIS_CARRY).as_deref() == Some("0"),
            ..Self::default() }
    }

    /// A ball pair's contact point keeps the impulse it carried when the feature it touches changes, as Studio does. The
    /// cache's match (feature id, then anchors within SLOP on both bodies, and a normal turned less than 25.8°) would drop
    /// it. The carry needs the one point on both steps and has no turn limit: Studio carried every probed turn up to 90°
    /// and started none cold. fo-probe/turn-write-θ (an anchored block's CFrame turned θ about the resting ball's centre,
    /// so its loaded contact turns θ in one step), start stationarity at the turned step, Studio / r-engine cold / r-engine carried:
    /// 10° 0.5700 / 3.270 / 0.5700, 45° 2.503 / 3.270 / 2.503, 70° 3.751 / 3.270 / 3.751, 90° 4.624 / 3.270 / 4.624 (the
    /// 10° write is the control: a write does not reset Studio's contact). A box pair or two points keep r-engine's cache as
    /// before, untraced in Studio. FRICTION-O fo-probe/link-* (a belt-train link landing on its
    /// 3.8-stud roller) and belt-train-transfer f3, Studio's kkt al_start stationarity (inertia, J and start multipliers
    /// only, linear/angular), replayed with r-engine's previous-step final multipliers. Studio, r-engine cold, r-engine carried:
    /// link-slide-off f13 (3.8° turn) 1.152/11.84, 1.636/0.0125, 1.148/11.83; link-pair-land f13 (both links, 16.1°)
    /// 1.156/30.35, 8.225/26.11, 1.154/30.27; belt-train f3 (7.5°) 0.6427/4.085, 1.003/3.173, 0.6414/4.107. Each is a
    /// link's face contact that became its edge as the roller turned (lever 0.008 → 0.362 stud at belt-train f3).
    /// link-slide-off f14 (1.570/1.030; carried 1.315/0.784) also needs the friction carried in its basis.
    fn carry_ball_point(cache: &mut Cache, old: Impulse, shapes: [&Shape; 2]) {
        if cache.len == 1 && shapes.iter().any(|s| matches!(s, Shape::Ball { .. })) {
            cache.points[0] = Impulse { feature: cache.points[0].feature, ..old };
        }
    }

    /// A warm point's starting friction forces along this step's [t1, t2].
    /// Studio carries a point's friction as its components in its last basis and starts this step's rows
    /// from them as they are, also where the basis has turned. Where it flips between n × X and n × Z (as the
    /// larger of |n.x| and |n.y| changes, which a roller does every few steps) the warm start points the
    /// friction in an unrelated direction for one step. That is Studio's, not a bug to fix: kkt al_start
    /// stationarity, Studio / r-engine projected / r-engine components, fo-probe/link-land-motor f20 1.520/1.291,
    /// 0.9435/0.5909, 1.520/1.290; belt-train-transfer f4 1.022/12.17, 0.8727/12.26, 1.022/12.12. The warm
    /// tangent penalty (share_tangent_penalties) sizes from these μ, so a turned contact's |F_t| is the
    /// components' length, not its projection's (shorter by the normal's turn). That matches Studio if Studio
    /// sizes from the μ it carries, which is untraced on a turned contact. Which way a flip points the friction
    /// depends on the two regimes' relative sign (friction_basis), which those stationarities, being norms, cannot see.
    /// `world` (R_ENGINE_TANGENT_BASIS_CARRY=0) projects the carried world-space force on this step's basis instead.
    fn warm_tangents(warm: &Impulse, t1: Vec3, t2: Vec3, world: bool) -> [f32; 2] {
        if world { [warm.tangent.dot(t1), warm.tangent.dot(t2)] } else { warm.basis }
    }

    /// A contact's two friction tangents. Studio 0.749 takes t1 = normalize(n × Z) when |n.x| is the normal's largest
    /// component and normalize(X × n) otherwise, then t2 = n × t1. FRICTION-O's wall captures (16 lanes, two
    /// bit-identical takes each, a box started sliding on a tilted wall), replayed per basis: every x-largest lane fits
    /// n × Z, 26 to 70 times closer at ψ45 (|n.x| 0.60 to 0.985) and 4.1 to 4.3 times at ψ60; the y-largest lanes fit
    /// n × X by 4.7 to 5.1 times; the +Z controls (z largest, |x| > |y|) fit n × X (pz-t20 5.2e-4 against n × Z 7.3e-3
    /// and n × Y 2.4e-3), so the switch is not |n.x| > |n.y|. Ties are not measured and take X × n. Those fits project
    /// the carried force, so they fix each regime's axis and not its sign; the sign shows once friction carries as basis
    /// components across a flip (warm_tangents). belt-train-transfer's Marker rides links whose normals cross
    /// |n.x| = |n.y| in the xy plane and moves out of plane at Studio's speed and direction with X × n (vz f4 -1.3e-3,
    /// f7 +6.6e-3, Studio -1.3e-3, +6.5e-3) and at the same speed the other way with n × X; its Parcel ends 0.36 off
    /// Studio at f105 with X × n and 11 with n × X. Negating only t1 or only t2 misses on some of f4-f8. The tangents are
    /// built on the unit direction, so they stay square to a float32 face normal 0.99999994 long (a ball resting on a
    /// floor keeps qx exactly 0, measure-contact/supported-restitution; a basis built on the shorter normal tilts t1 by
    /// 1.19e-7 into it, and the resting creep then turns the ball by 2.3e-12 at frame 4). `glam` keeps the previous
    /// basis, glam's on the same unit direction (R_ENGINE_NEXTGEN_FRICTION_BASIS=0).
    fn friction_basis(normal: Vec3, glam: bool) -> (Vec3, Vec3) {
        let direction = normal.normalize();
        if glam {
            let t1 = direction.any_orthonormal_vector();
            return (t1, direction.cross(t1));
        }
        let a = direction.abs();
        let t1 = if a.x > a.y && a.x > a.z { direction.cross(Vec3::Z) } else { Vec3::X.cross(direction) }.normalize();
        (t1, direction.cross(t1))
    }

    fn stepping(bodies: &Bodies, id: BodyId, tick: Substep) -> bool {
        let m = &bodies.meta[id];
        bodies.inv_mass[id] > 0.0 && m.prepared && !m.held && tick.duration(m.clock()).is_some()
    }

    /// The velocity of an end that is not solved in this step: an anchored part's prescribed velocity, and for a
    /// sleeping body or one on another clock its retained velocity (SLEEP, s06/stack5: the awake top box keeps sliding
    /// at twice the floor creep relative to the sleeping one below it).
    fn fixed_velocity(bodies: &Bodies, id: BodyId, offset: Vec3) -> Vec3 {
        bodies.velocity.linear[id] + bodies.velocity.spin[id].cross(offset)
    }

    /// The inverse effective mass a boundary body would add to a row along `axis` at `offset`, for contact compliance
    /// (SLEEP: a sleeping support still counts its mass in the contact's compliance).
    fn boundary_inverse_mass(bodies: &Bodies, id: BodyId, offset: Vec3, axis: Vec3) -> f64 {
        if bodies.inv_mass[id] == 0.0 { return 0.0; }
        let r = offset.cross(axis);
        f64::from(bodies.inv_mass[id] + r.dot(bodies.inv_inertia[id] * r))
    }

    /// The velocity a solve starts from (its first iterate v0) at a point on a solved body. The kernel's v0 and the
    /// contact rules read the same value from here.
    fn start_velocity(bodies: &Bodies, id: BodyId, offset: Vec3, gravity: Vec3, dt: f32) -> Vec3 {
        Self::start_linear(bodies, id, gravity, dt) + Self::start_spin(bodies, id, dt).cross(offset)
    }

    /// A solved body's v0 velocity: before this step's gravity, and under [`unkicked_start`] before the frame's script
    /// impulses, which only its unconstrained velocity then carries.
    fn start_linear(bodies: &Bodies, id: BodyId, gravity: Vec3, dt: f32) -> Vec3 {
        let usual = if bodies.meta[id].near { bodies.before_contact_forces.linear[id] }
            else { bodies.meta[id].unfolded.map_or(bodies.velocity.linear[id], |(linear, _)| linear) - gravity * dt };
        bodies.meta[id].unkicked.filter(|_| unkicked_start()).and_then(|(linear, _)| linear).unwrap_or(usual)
    }

    /// A solved body's v0 spin: the spin before this step's damping, or under [`unkicked_start`] the written spin on the
    /// solve that takes an angular impulse.
    fn start_spin(bodies: &Bodies, id: BodyId, dt: f32) -> Vec3 {
        match bodies.meta[id].unkicked.filter(|_| unkicked_start()) {
            Some((_, Some(written))) => written,
            _ => Self::undamped_spin(bodies, id, dt),
        }
    }

    /// The spin before this step's damping. The substep loop snapshots a near body's spin before it damps it.
    fn undamped_spin(bodies: &Bodies, id: BodyId, dt: f32) -> Vec3 {
        if bodies.meta[id].near { bodies.before_contact_forces.spin[id] }
        else { bodies.meta[id].unfolded.map_or(bodies.velocity.spin[id], |(_, spin)| spin) / (-0.051295 * dt).exp() }
    }

    pub fn step(&mut self, bodies: &mut Bodies, contacts: &mut Contacts, islands: &mut Islands, rows: &mut [Row], distances: &[(usize, DistanceGeometry)], tick: Substep) {
        self.eqs.clear();
        self.substep = tick.index.wrapping_sub(self.frame_first);
        for id in self.folded.drain(..) {
            if let Some(meta) = bodies.meta.get_mut(id) { meta.unfolded = None; }
        }
        let gravity = tick.gravity;
        let roll_plain = self.roll_plain;
        let ball_feature_strict = self.ball_feature_strict;
        let tangent_world_carry = self.tangent_world_carry;
        let admission = Self::box_admission(bodies, contacts, tick);
        let mut manifold = Manifold::default();
        for (pair_index, (pair, cache)) in contacts.current.iter_mut().enumerate() {
            let (a, b) = (&bodies.shapes[pair.0], &bodies.shapes[pair.1]);
            let (i, j) = (a.body, b.body);
            let Some((_, dt)) = tick.nextgen_pair(bodies, [i, j]) else { continue };
            cache.seen = true;
            let mut poses = [&a.pose, &b.pose];
            let mut centres = [bodies.pos[i], bodies.pos[j]];
            if !contacts.retained.is_empty()
                && let Ok(index) = contacts.retained.binary_search_by_key(&*pair, |entry| entry.pair) {
                let old = &mut contacts.retained[index];
                let fixed = usize::from(old.fixed == pair.1);
                poses[fixed] = &old.old_pose;
                if !old.moved { centres[fixed] = old.old_centre; }
                old.used = true;
            }
            let held = !contacts.held.is_empty() && (contacts.held.contains(&i) || contacts.held.contains(&j));
            let hit = if held {
                cache.nextgen_manifold_with(&a.shape, poses[0], &b.shape, poses[1], HELD_MARGIN, &mut manifold)
            } else {
                cache.nextgen_manifold(&a.shape, poses[0], &b.shape, poses[1], &mut manifold)
            };
            if !hit || !manifold.normal.is_finite() || manifold.len == 0
                || manifold.points[..manifold.len as usize].iter().any(|p| !p.pos.is_finite() || !p.depth.is_finite()) {
                cache.len = 0;
                continue;
            }
            // A new contact may have to wait for overlap first (`first_contact_tolerance`), and box on box keeps its rows
            // only while it overlaps (`box_rows_need_overlap`). With R_ENGINE_BOX_OVERLAP=0 a new box–box pair follows
            // `box_admission` instead and a kept one keeps its rows.
            let recheck = cache.len != 0 && Self::box_rows_need_overlap(&a.shape, &b.shape);
            if (cache.len == 0 || recheck) && !held && match admission.get(pair_index).copied().flatten() {
                Some(admit) => !admit,
                None => Self::first_contact_tolerance(&a.shape, &b.shape)
                    .is_some_and(|touch| manifold.points[..manifold.len as usize].iter().all(|p| p.depth <= touch)),
            } {
                cache.len = 0;
                continue;
            }
            let prior = (cache.len == 1).then(|| cache.points[0]);
            cache.refresh(&manifold, poses[0], poses[1], SLOP);
            if !ball_feature_strict && let Some(prior) = prior { Self::carry_ball_point(cache, prior, [&a.shape, &b.shape]); }
            let (friction, elasticity) = a.material.combine(b.material);
            let ends = [i, j];
            let solved = ends.map(|id| Self::stepping(bodies, id, tick));
            if !solved[0] && !solved[1] { continue; }
            let normal = manifold.normal;
            let (t1, t2) = Self::friction_basis(normal, self.glam_basis);
            let mass = Self::reference_mass(bodies, ends, solved);
            for (point, p) in manifold.points[..cache.len].iter().enumerate() {
                let offsets = [p.pos - centres[0], p.pos - centres[1]];
                let start = |side: usize| if solved[side] { Self::start_velocity(bodies, ends[side], offsets[side], gravity, dt) }
                    else { Self::fixed_velocity(bodies, ends[side], offsets[side]) };
                let approach = normal.dot(start(1) - start(0));
                // Restitution targets e·|v_n| of the approaching start velocity (solver-probes/bounce, to 4e-6 stud/s).
                let bounce = if approach <= -BOUNCE_FLOOR { -f64::from(elasticity) * f64::from(approach) } else { 0.0 };
                let warm = cache.points[point];
                let depth = f64::from(p.depth);
                // A sliding contact's allowance shrinks with its start-of-step slip speed: 0.05 − 0.0026264·(v_t − 1),
                // floored at −0.0025263177 (NEXTGEN-MEASURE round 5: slides of 5 to 30 stud/s, any μ, size or yaw).
                let relative = start(1) - start(0);
                let slip = f64::from((relative - normal * relative.dot(normal)).length());
                let mut allowance = (ALLOWANCE - SLIDE_ALLOWANCE * (slip - 1.0).max(0.0)).max(slide_allowance_floor());
                // A rolling contact's allowance shrinks to 0.05·(|g| + 0.1)/|ω|² once its start-of-step relative spin
                // passes √(|g| + 0.1). It rolls when its start-of-step slip is under 1 stud/s on this step and on its
                // last one (FRICTION-O fo-spin/*: balls of diameter 2, 4 and 8 rolling sunk 0.025–0.04 stud into a 28°
                // ramp at gravity 196.2 and 98.1 give 0.0500·|g| on every residue; loaded balls spun on a plate give
                // 0.1 at zero gravity and 0.30 at 0.2 to 1e-7 stud, shrink one step after their slip falls under 1, and
                // never while it stays above, as an unloaded ball spinning on a frictionless contact does).
                let spin = |side: usize| if solved[side] { Self::start_spin(bodies, ends[side], dt) }
                    else { bodies.velocity.spin[ends[side]] };
                let turn = f64::from((spin(1) - spin(0)).length_squared());
                let weight = f64::from(gravity.length()) + ROLL_WEIGHT;
                if !roll_plain && slip < ROLL_SLIP && f64::from(warm.slip) < ROLL_SLIP && turn > weight {
                    allowance = allowance.min(ALLOWANCE * weight / turn);
                }
                cache.points[point].slip = slip as f32;
                let shift = if depth > allowance { (depth - allowance) * RESOLUTION } else { 0.0 };
                let shift32 = if depth > allowance { (p.depth - allowance as f32) * RESOLUTION as f32 } else { 0.0 };
                let make = |axis: Vec3, target: f64, kind: Kind, lagged: f64| {
                    let mut eq = Eq { body: [FIXED; 2], local: [FIXED; 2], j: [[0.0; 6]; 2], target, lo: 0.0, hi: f64::INFINITY, capped: false,
                        alpha: 0.0, rho: 0.0, k: 0.0, mu: 0.0, kind, curved: false, friction: f64::from(friction), mass, lagged, shift: 0.0, shift32: 0.0,
                        force: 0.0,
                        exits: false,
                        left: false,
                        pin: false,
                        soft: 0.0,
                        rail: false,
                        angular: false, joint: false, rigid: false, owner: None, block: 0, scale: JOINT_PENALTY, position_scale: JOINT_PENALTY, positional: false, sign: 1.0, boundary: 0.0, boundary_pose: 0.0, arm: None, span: None, write: Write::None, magnitude_axes: 1, active: false, p: 0.0, h: [0.0; 3], logged: Logged::AsSolved };
                    let jac = [row6(-axis, offsets[0].cross(-axis)), row6(axis, offsets[1].cross(axis))];
                    for side in 0..2 {
                        if solved[side] {
                            eq.body[side] = ends[side] as u32;
                            eq.j[side] = jac[side];
                        } else {
                            eq.target -= f64::from(axis.dot(Self::fixed_velocity(bodies, ends[side], offsets[side])) * if side == 0 { -1.0 } else { 1.0 });
                            eq.boundary += Self::boundary_inverse_mass(bodies, ends[side], offsets[side], axis);
                            let id = ends[side];
                            if kind == Kind::Normal && bodies.inv_mass[id] > 0.0 && !bodies.meta[id].prepared && !bodies.meta[id].held {
                                // Studio s06/stack5 PH32–36: the fixed lower box contributes its last
                                // correction (−0.00009326 stud) and its pose mass to the normal row.
                                let arm = offsets[side].cross(axis);
                                let spin = arm.dot(bodies.inv_inertia[id] * arm);
                                eq.boundary_pose += f64::from(bodies.meta[id].joint_pose_scale)
                                    * (f64::from(bodies.inv_mass[id]) + f64::from(spin) / POSITION_ANGULAR);
                                let correction = bodies.correction.linear[id] + bodies.correction.spin[id].cross(offsets[side]);
                                let direction = if side == 0 { -1.0 } else { 1.0 };
                                eq.shift -= direction * f64::from(bodies.meta[id].last_pose_dt) * f64::from(axis.dot(correction));
                            }
                        }
                    }
                    eq
                };
                let lagged = f64::from(warm.normal);
                let mut n = make(normal, bounce, Kind::Normal, lagged);
                n.shift32 = if n.shift == 0.0 { shift32 } else { 0.0 };
                n.shift += shift;
                n.mu = lagged * f64::from(dt);
                n.write = Write::Point { pair: pair_index as u32, point: point as u8, t1, t2 };
                let mut first = make(t1, 0.0, Kind::Tangent, lagged);
                let mut second = make(t2, 0.0, Kind::TangentSecond, lagged);
                first.lo = f64::NEG_INFINITY;
                second.lo = f64::NEG_INFINITY;
                let carried = Self::warm_tangents(&warm, t1, t2, tangent_world_carry);
                first.mu = f64::from(carried[0] * dt);
                second.mu = f64::from(carried[1] * dt);
                self.eqs.extend([n, first, second]);
            }
            for (side, &id) in ends.iter().enumerate() {
                if solved[side] { bodies.meta[id].contact = true; }
            }
            if solved[0] && solved[1] { islands.join(i, j); }
        }
        contacts.retained.retain(|entry| !entry.used);
        debug_assert!(distances.windows(2).all(|pair| pair[0].0 < pair[1].0));
        if !contacts.held.is_empty() { contacts.held.retain(|&id| bodies.live(id) && !Self::stepping(bodies, id, tick)); }
        let mut distance_index = 0;
        for (index, row) in rows.iter_mut().enumerate() {
            let write = if distances.get(distance_index).is_some_and(|(slot, _)| *slot == index) {
                let geometry = distance_index;
                distance_index += 1;
                Write::Distance { row: index as u32, geometry }
            } else { Write::Row(index as u32) };
            let [a, b] = row.bodies;
            if !row.valid() || !bodies.live(a) || !bodies.live(b) || bodies.meta[a].world != bodies.meta[b].world || bodies.meta[a].held || bodies.meta[b].held
                || !bodies.meta[a].prepared && !bodies.meta[b].prepared || (bodies.inv_mass[a] == 0.0 && bodies.inv_mass[b] == 0.0) {
                row.impulse = 0.0;
                continue;
            }
            let Some((_, dt)) = tick.nextgen_pair(bodies, [a, b]) else { continue };
            let mut jacobian = row.jacobian;
            if a == b {
                let [first, second] = jacobian;
                jacobian = [super::rows::Jacobian { linear: first.linear + second.linear, angular: first.angular + second.angular }, Default::default()];
            }
            let ends = if a == b { [a, a] } else { [a, b] };
            let solved = [Self::stepping(bodies, ends[0], tick), a != b && Self::stepping(bodies, ends[1], tick)];
            if !solved[0] && !solved[1] { continue; }
            // A mover force (`Row::applied`) is no row to Studio: its impulse joins ṽ, the solve's inertial target, after
            // gravity and spin damping, while v0, the first iterate, stays without it (a near body's v0 is the snapshot
            // before contact forces; any other body's comes from `unfolded`, its velocity before the first fold); a body
            // with nothing else to solve has no solve. Studio 0.749 harness-scale traces: movers/rigid-position-size's first solve logs
            // inertial_term_before 0.1340000023 at gravity 0 with no row for its 20 Torques (as rows r-engine logged 0), and
            // fuzz/rocket-propulsion-77 solves only the steps where the rocket's body touches its target (solves 671 and
            // 673 of 670-673, 27.20006 and 153.76589 before iteration 0).
            if row.applied && !solved_forces() {
                let p = f64::from(row.min_impulse);
                for side in 0..2 {
                    if !solved[side] { continue; }
                    let (id, j) = (ends[side], jacobian[side]);
                    if bodies.meta[id].unfolded.is_none() {
                        bodies.meta[id].unfolded = Some((bodies.velocity.linear[id], bodies.velocity.spin[id]));
                        self.folded.push(id);
                    }
                    let inv_mass = f64::from(bodies.inv_mass[id]);
                    let linear = [j.linear.x, j.linear.y, j.linear.z].map(|x| (f64::from(x) * p * inv_mass) as f32);
                    let spin = mul3(&mat(bodies.inv_inertia[id]), [j.angular.x, j.angular.y, j.angular.z].map(|x| f64::from(x) * p)).map(|x| x as f32);
                    bodies.velocity.linear[id] += Vec3::from(linear);
                    bodies.velocity.spin[id] += Vec3::from(spin);
                }
                // Kept on purpose from the row form: `constrained` and the island join keep r-engine's old sleep (sleep.rs
                // free fall), rate (rate.rs) and integration (`integrated` in physics/mod.rs) and island membership for a
                // force-only body. Studio's treatment of those is not measured yet; they are the first suspects for
                // movers/rocket-contact-start's first solve (Studio 9 bodies and 4 constraints, r-engine 2 and 4).
                bodies.meta[a].constrained = true;
                bodies.meta[b].constrained = true;
                row.impulse = row.min_impulse;
                if solved[0] && solved[1] { islands.join(a, b); }
                continue;
            }
            bodies.meta[a].constrained = true;
            bodies.meta[b].constrained = true;
            let mass = Self::reference_mass(bodies, ends, solved);
            let angular = jacobian.iter().all(|j| j.linear == Vec3::ZERO);
            // 0.3 stud per step by default: solver-probes/joint-offset's 2-stud gap closed 0.3 on each birth step, the coarse
            // one included. A source with another measured cap passes it (CONSTRAINTS-A's rail edits).
            let limit = row.position_cap.map_or(if angular { f64::INFINITY } else { JOINT_STEP }, |cap| f64::from(cap.abs()));
            // The row sources give the legacy solver's pose speed, −error·(1 − 9^−ticks)/dt for a linear row; the Next
            // Generation solver targets the error itself, at most 0.3 stud a step (solver-probes/joint-offset).
            let ticks = (240.0 * dt).round().max(1.0) as i32;
            let fraction = if angular { 1.0 } else { 1.0 - (1.0f64 / 9.0).powi(ticks) };
            let capped = limit.is_finite() && row.error.is_some_and(|error| f64::from(error).abs() > limit);
            let mut eq = Eq { body: [FIXED; 2], local: [FIXED; 2], j: [[0.0; 6]; 2], target: f64::from(row.target), capped, shift32: 0.0,
                lo: f64::from(row.min_impulse), hi: f64::from(row.max_impulse), alpha: 0.0, rho: 0.0, k: 0.0, mu: 0.0, kind: Kind::Bounded,
                friction: 0.0, mass, curved: row.pivot_start && row.error.is_some(), lagged: 0.0, shift: row.error.map(|error| -f64::from(error))
                    .or_else(|| row.position_target.map(|t| f64::from(t) * f64::from(dt) / fraction)).map_or(0.0, |shift| shift.clamp(-limit, limit)),
                pin: row.pivot_start && row.error.is_some(),
                angular, joint: true, rigid: row.rigid, owner: row.mechanism, block: row.block, scale: row.penalty_scale.map_or(JOINT_PENALTY, f64::from),
                position_scale: row.position_penalty_scale.or(row.penalty_scale).map_or(JOINT_PENALTY, f64::from), positional: row.error.is_some() || row.position_target.is_some(), sign: 1.0, boundary: 0.0, boundary_pose: 0.0,
                arm: row.position_arm.map(|arms| arms.map(|arm| [f64::from(arm.x), f64::from(arm.y), f64::from(arm.z)])),
                span: row.position_span.map(|span| [f64::from(span.x), f64::from(span.y), f64::from(span.z)]),
                rail: row.position_rail,
                force: 0.0,
                exits: false,
                left: false,
                soft: f64::from(row.soft),
                write, magnitude_axes: 1, active: false, p: 0.0, h: [0.0; 3], logged: row.logged };
            let cached_dt = if row.impulse_dt > 0.0 { row.impulse_dt } else { dt };
            eq.lagged = (f64::from(row.impulse) / f64::from(cached_dt)).abs();
            let h = f64::from(dt);
            if let Some(force) = row.force {
                // Backward Euler of f = −k·(x + h·J v) − d·J v: impulse h·f, Hessian weight h·(d + h·k).
                let (k, d) = (f64::from(force.stiffness), f64::from(force.damping));
                eq.kind = Kind::Force;
                eq.positional = false;
                eq.k = if row.clamped_extension { h * d } else { h * (d + h * k) };
                eq.alpha = h * k * f64::from(force.extension);
                eq.target = 0.0;
                eq.hi = f64::from(force.max_force).abs() * h;
                eq.lo = -eq.hi;
                eq.shift = 0.0;
            } else if row.min_impulse == row.max_impulse {
                eq.kind = Kind::Prescribed;
                eq.shift = 0.0;
                eq.positional = false;
            } else if row.min_impulse == 0.0 && (row.max_impulse == f32::INFINITY || row.warm_start_normal) {
                // A one-sided row (a limit, a taut rope) behaves as a contact's normal: slack, it keeps its penalty in
                // the matrix and applies no force.
                eq.kind = Kind::Normal;
            } else if row.min_impulse == f32::NEG_INFINITY && row.max_impulse == 0.0 {
                // The same row authored from the other side: solve it flipped.
                eq.kind = Kind::Normal;
                eq.sign = -1.0;
                eq.shift = -eq.shift;
                eq.lo = 0.0;
                eq.hi = f64::INFINITY;
            }
            for side in 0..2 {
                let jac = jacobian[side];
                if solved[side] {
                    eq.body[side] = ends[side] as u32;
                    eq.j[side] = row6(jac.linear, jac.angular);
                } else if side == 0 || a != b {
                    let id = ends[side];
                    let v = if bodies.inv_mass[id] > 0.0 && !bodies.meta[id].prepared { (Vec3::ZERO, Vec3::ZERO) } else { (bodies.velocity.linear[id], bodies.velocity.spin[id]) };
                    eq.target -= f64::from(jac.linear.dot(v.0) + jac.angular.dot(v.1));
                }
            }
            if eq.sign < 0.0 {
                // After the fixed ends' motion is folded into the target, so the whole row flips.
                eq.target = -eq.target;
                for x in eq.j.iter_mut().flatten() { *x = -*x; }
            }
            // A ControllerManager's walk (CONTROLLER-O): its stand row carries `Row::disc`, and the two rows marked
            // `Row::tangent` right after it are its tangent pair, bounded by disc·p_n in the disc branch as a contact's
            // friction is. Only the marker pairs joint rows, so a rope or a stop (a joint Normal too) never gains a disc.
            if row.disc > 0.0 && eq.kind == Kind::Normal && eq.sign > 0.0 { eq.friction = f64::from(row.disc); }
            if row.tangent != 0 {
                let normal = self.eqs.len().checked_sub(usize::from(row.tangent)).map(|i| self.eqs[i]);
                let after_first = row.tangent == 1 || self.eqs.last().is_some_and(|first| first.kind == Kind::Tangent);
                if after_first && normal.is_some_and(|n| n.joint && n.kind == Kind::Normal && n.friction > 0.0 && n.body == eq.body) {
                    eq.kind = if row.tangent == 1 { Kind::Tangent } else { Kind::TangentSecond };
                }
            }
            eq.mu = eq.warm_start(row, h);
            // A passive rope keeps ρ = 20·μ̄ however hard it pulls: the multiplier starts from its lagged force above, the
            // penalty doesn't. Only a passive rope is a warm-started normal with its own PenaltyScaling and no Row::warm
            // impulse: a ControllerManager row has a scale but is Row::warm, a torsion stop or a winch is a warm-started
            // normal without one. In Studio 0.749's trace of nextgen-mech/cable-12-load-1000 (12
            // links of 0.0216 under 21.6, residue 2) the second solve's first AL error is 6.31377e-4 from the same start
            // feasibility 3.2274e-4; the lagged penalty gave 6.96e-4. Without it every solve's PCR counts and per-AL errors
            // match the trace through the first position correction.
            if eq.kind == Kind::Normal && row.warm_start_normal && !row.warm && row.penalty_scale.is_some()
                && super::constraints::rope_chain_rule() {
                // A rope that pulled nothing on the previous step adds no curvature: fuzz-reduce-c1/r1387-nocontact (a wedge
                // born on a rope 1.5 stud past its length, off-centre attachments) matches Studio's first frame to 4.6e-5
                // stud without it and 0.154 with it, while r1523-nofloor (0.95 -> 0.10) and rotor-pendulum (0.84 -> 0.44
                // stud peak) need it on the ropes already pulling.
                if eq.lagged == 0.0 { eq.span = None; eq.arm = None; }
                // Its velocity row is linear too: no second-order distance geometry until it has pulled. Studio 0.749
                // zz-probe/birth-force-lanes (a cube born exactly at a rope's Length, moving sideways at 98 stud/s, residue
                // 3): the rope stays linear through the 1t birth step and the first 2t step, where it first pulls, so the
                // cube drifts out to 8.052 before the 0.05 allowance catches it. Frame 1 lands on Studio's to the bit
                // (x 7.7967086, vx -19.2646103), where the second-order row held 8.0002 like a rod (x 7.7463269); frames 2-7
                // stay within 7e-5 of Studio, where they were 0.05 off. Studio's solver trace shows no position-stage work
                // on that rope in either step.
                if eq.lagged == 0.0 && super::constraints::rope_fresh_linear()
                    && let Write::Distance { row, .. } = eq.write { eq.write = Write::Row(row); }
                eq.lagged = 0.0;
            }
            if solved[0] && solved[1] { islands.join(a, b); }
            self.eqs.push(eq);
        }
        if self.eqs.is_empty() { return; }
        self.partition(bodies, tick);
        for i in 0..self.order.len() {
            let island = self.order[i] as usize;
            self.solve_island(bodies, contacts, rows, distances, island, gravity);
        }
        self.solves += self.groups.sizes().len() as u64;
        if let Some(trace) = &mut self.trace { trace.flush(); }
    }

    /// How deep a new contact must be before it counts; `None` when it counts on touching.
    /// - A ball on a flat-faced solid counts at once (FRICTION-O rule 1, shapes/*-on-* frame 1 at all four residues;
    ///   NEXTGEN-MEASURE round 2, solver-probes/rest-creep frame 1).
    /// - Every other pair needs strict overlap, so one created exactly touching gets its contact one 240 Hz tick
    ///   late: a wedge set on a floor first falls 0.8175/240 (shapes/wedge-on-*, drop/wedge-flat-low).
    /// - Box on box is strict too, with its depth read in float32 in each box's frame (collide/framed.rs
    ///   `round_to_faces`): boxes at y = 0.5, 1.5, 2.5, 3.5 falling together leave L3 1.19e-7 into L2, which Studio
    ///   admits on tick 3 (nextgen-triage/stack-touching-three and -four), and measure-contact/incline's 48 lanes all
    ///   match Studio at frame 1 with it. `box_rows_need_overlap` is the other half of the rule. With R_ENGINE_BOX_OVERLAP=0
    ///   which new box–box pairs wait is `box_admission`.
    fn first_contact_tolerance(a: &super::collide::Shape, b: &super::collide::Shape) -> Option<f32> {
        use super::collide::Shape::{self, Ball, Box, CornerWedge, Hull, Wedge};
        let faced = |s: &Shape| matches!(s, Box { .. } | Wedge { .. } | CornerWedge { .. } | Hull { .. });
        match (a, b) {
            (Ball { .. }, s) | (s, Ball { .. }) if faced(s) => None,
            (Box { .. }, Box { .. }) if !super::collide::c7_on() => Some(1e-4),
            _ => Some(0.0),
        }
    }

    /// Whether each new box–box pair of this substep is admitted (FLOAT-O C7; `None` for every other pair, which keeps
    /// `first_contact_tolerance`). r-engine's box–box depth reads 0 < d < 1 ulp at an exact zero gap where Studio's reads 0
    /// (TRIAGE-O floor3; EVENTS-O floor3 and servo3; perf-baseline/tower-ten-high top 0.754 against 6.2e-4). After the
    /// framed float32 reading (`round_to_faces`), a pair with any overlap is admitted when it is deeper than 1e-4,
    /// when an end is anchored or kinematic (`inv_mass` 0: strict admission, as friction rule 1 and the birth
    /// overlaps against anchored parts), when it closes along its normal at the start velocities, or when it overlaps at
    /// its first NextGen test and an end is in its first frame (born overlapping). Studio 0.749 float-probes/side-seed2
    /// (r0, 2 identical traced takes): R55, R11 and R22, box pairs made one float32 step into each other along x (2.98e-8
    /// to 1.19e-7 from the relative centre) on a floor, neither closing nor seeded, get their 4 rows on substep 1, before
    /// any floor contact. A pair that re-enters the pair list
    /// later has no such take and keeps the closing and seeding tests. A sleeping, held or
    /// other-clock end is not strict: its pair goes by closing (at its retained velocity) and seeding like any other.
    /// A smaller overlap that is not closing waits unless an end is seeded: a solved end of a contact kept from the last
    /// substep (read before this substep's narrowphase, so a kept pair that separates now still seeds; not measured) or
    /// of a pair admitted by the tests above. Only solved ends seed, so an anchored floor's other contacts seed nothing,
    /// and only box–box pairs are decided here, so a new box-on-wedge or box-on-ball contact seeds nothing until kept.
    /// Studio 0.749 float-probes/tower-levels (untraced, poses only): one level held per frame, the co-fall overlaps
    /// {L4,L5} 4.77e-7 and {L8,L9} 9.54e-7 between free boxes move neither box; Studio's solver traces (measure-contact/
    /// box-cofall-admit lanes 4 and 8, perf-baseline/tower-ten-high solve 5260) admit such a pair and drop it on the next
    /// solve without overlap, which is the default rule (`box_rows_need_overlap`), so this waiting is
    /// R_ENGINE_BOX_OVERLAP=0's. tower-levels' poses match either way (its pin test passes with the rule on).
    /// nextgen-triage/stack-touching-* r0: L2–L3 at 1.19e-7 is admitted on tick 3, with L1–L2. Pair order does not
    /// matter: waiting pairs are decided after every seed, and an admitted waiting pair seeds both its ends in turn, to a
    /// fixpoint (`seed_waiting`). One pass instead leaves tower-levels' third birth phase 0.33 stud off where the
    /// fixpoint is 1.9e-6; the rest of the NextGen board is the same either way.
    fn box_admission(bodies: &Bodies, contacts: &Contacts, tick: Substep) -> Vec<Option<bool>> {
        use super::collide::Shape::Box;
        let gravity = tick.gravity;
        let mut seeded = vec![false; bodies.meta.len()];
        let mut out = vec![None; contacts.current.len()];
        // The default rule admits every overlap and drops it once gone (`box_rows_need_overlap`): nothing waits.
        if !super::collide::c7_on() || box_overlap_rule() { return out; }
        let mut waiting = Vec::new();
        let mut manifold = Manifold::default();
        for (index, (pair, cache)) in contacts.current.iter().enumerate() {
            let (a, b) = (&bodies.shapes[pair.0], &bodies.shapes[pair.1]);
            let ends = [a.body, b.body];
            let Some((_, dt)) = tick.nextgen_pair(bodies, ends) else { continue };
            let solved = ends.map(|id| Self::stepping(bodies, id, tick));
            let fixed = ends.map(|id| bodies.inv_mass[id] == 0.0);
            if cache.len > 0 {
                for side in 0..2 { if solved[side] { seeded[ends[side]] = true; } }
                continue;
            }
            if !matches!((&a.shape, &b.shape), (Box { .. }, Box { .. })) { continue; }
            // The manifold `step` reads: from a copy of the pair's cache, so the flush edge a touching birth leaves in its
            // `BoxEdge` still holds (a box born on a strip with a floor edge flush at its side reads 0 along x afresh, and
            // fell through once the strip went: pyramid-gap-*, slot-single-edge), at a kept-asleep end's retained pose.
            let mut poses = [&a.pose, &b.pose];
            let mut centres = [bodies.pos[ends[0]], bodies.pos[ends[1]]];
            if let Ok(kept) = contacts.retained.binary_search_by_key(pair, |entry| entry.pair) {
                let old = &contacts.retained[kept];
                let held = usize::from(old.fixed == pair.1);
                poses[held] = &old.old_pose;
                centres[held] = old.old_centre;
            }
            let mut probe = *cache;
            if !probe.nextgen_manifold(&a.shape, poses[0], &b.shape, poses[1], &mut manifold)
                || manifold.len == 0 || !manifold.normal.is_finite() { continue; }
            let Some(deepest) = manifold.points[..usize::from(manifold.len)].iter().max_by(|p, q| p.depth.total_cmp(&q.depth)) else { continue };
            if deepest.depth.is_nan() || deepest.depth <= 0.0 {
                out[index] = Some(false);
                continue;
            }
            let start = |side: usize| {
                let offset = deepest.pos - centres[side];
                if solved[side] { Self::start_velocity(bodies, ends[side], offset, gravity, dt) } else { Self::fixed_velocity(bodies, ends[side], offset) }
            };
            let closing = manifold.normal.dot(start(1) - start(0)) < 0.0;
            let born = !cache.seen && (bodies.meta[ends[0]].first || bodies.meta[ends[1]].first);
            if deepest.depth > 1e-4 || fixed[0] || fixed[1] || closing || born {
                out[index] = Some(true);
                for side in 0..2 { if solved[side] { seeded[ends[side]] = true; } }
            } else {
                out[index] = Some(false);
                waiting.push((index, ends));
            }
        }
        seed_waiting(&waiting, &mut seeded, &mut out);
        out
    }

    /// Whether a kept contact must still overlap to keep its rows: box on box, which Studio 0.749 re-tests every solve.
    /// measure-contact/box-cofall-admit (pairs of boxes falling together, Studio solver trace): a pair gets rows on the
    /// solves where float32 rounding leaves the top box inside the lower one and loses them on the next solve that leaves
    /// a gap of 0 or more, e.g. the pair meeting at y = 8 has rows on frame 1's second solve, none on frames 2 to 4, and
    /// rows on every solve from frame 5; r-engine matches every lane's solves with this rule.
    /// In perf-baseline/tower-ten-high the same rule gives Studio's islands solve for solve on frames 1 to 6; kept rows
    /// would chain the co-falling pairs a tick early (top 0.754 against 6.2e-4). Matches measure-contact/lift-margin's
    /// awake lanes, which lose their rows at any gap, 0 included. A held contact keeps `HELD_MARGIN`.
    fn box_rows_need_overlap(a: &super::collide::Shape, b: &super::collide::Shape) -> bool {
        use super::collide::Shape::Box;
        box_overlap_rule() && super::collide::c7_on() && matches!((a, b), (Box { .. }, Box { .. }))
    }

    /// The mass a row's penalty is scaled by: its solved end's, the lighter of two solved ends'.
    fn reference_mass(bodies: &Bodies, ends: [BodyId; 2], solved: [bool; 2]) -> f64 {
        let mass = |side: usize| f64::from(bodies.meta[ends[side]].mass);
        match solved {
            [true, true] => mass(0).min(mass(1)),
            [true, false] => mass(0),
            _ => mass(1),
        }
    }

    /// Partition the emitted rows at this physical start. Only bodies without
    /// a mobile partner enter the common block-diagonal island.
    fn partition(&mut self, bodies: &Bodies, tick: Substep) {
        let count = bodies.meta.len();
        if self.slot.len() < count { self.slot.resize(count, FIXED); self.parent.resize(count, FIXED); }
        self.members.clear();
        for eq in &self.eqs {
            for &id in &eq.body {
                if id != FIXED && self.slot[id as usize] == FIXED {
                    self.slot[id as usize] = self.members.len() as u32;
                    self.parent[id as usize] = id;
                    self.members.push(id as usize);
                }
            }
        }
        fn root(parent: &mut [u32], mut id: u32) -> u32 {
            while parent[id as usize] != id {
                parent[id as usize] = parent[parent[id as usize] as usize];
                id = parent[id as usize];
            }
            id
        }
        self.counts.clear();
        self.counts.resize(self.members.len(), 0);
        for eq in &self.eqs {
            if eq.body[0] != FIXED && eq.body[1] != FIXED && eq.body[0] != eq.body[1] {
                let (a, b) = (root(&mut self.parent, eq.body[0]), root(&mut self.parent, eq.body[1]));
                if a != b {
                    let r = a.min(b);
                    self.parent[a.max(b) as usize] = r;
                    self.counts[self.slot[r as usize] as usize] = 1;
                }
            }
        }
        self.groups.clear();
        self.islands.clear();
        self.order.clear();
        self.order.resize(self.members.len(), FIXED);
        self.member_island.clear();
        for &id in &self.members {
            let r = root(&mut self.parent, id as u32);
            let rk = self.slot[r as usize] as usize;
            if self.order[rk] == FIXED {
                let m = &bodies.meta[r as usize];
                let (stride, _) = tick.duration(m.clock()).expect("solved body has a physical start");
                let next = self.islands.len() as u32;
                let (slot, solve, index) = self.groups.assign(m.world, stride, self.counts[rk] != 0, next);
                if slot == next {
                    self.islands.push(Island { stride, solve, index, ..Island::default() });
                }
                self.order[rk] = slot;
            }
            self.member_island.push(self.order[rk]);
        }
        // The coverage pile had ten bodies in a solve with only two contact points.
        // A body without a row has a mass block and keeps its free velocity.
        for &id in &bodies.awake {
            let m = &bodies.meta[id];
            if self.slot[id] != FIXED || !m.prepared || m.held || bodies.inv_mass[id] == 0.0 { continue; }
            let Some((stride, _)) = tick.duration(m.clock()) else { continue };
            if let Some(group) = self.groups.batch(m.world, stride) {
                self.slot[id] = self.members.len() as u32;
                self.members.push(id);
                self.member_island.push(group);
            }
        }
        let members = self.members.len();
        let islands = self.islands.len();
        self.counts.clear();
        self.counts.resize(2 * islands, 0);
        for &k in &self.member_island { self.counts[k as usize] += 1; }
        for eq in &self.eqs {
            let body = if eq.body[0] != FIXED { eq.body[0] } else { eq.body[1] };
            self.counts[islands + self.member_island[self.slot[body as usize] as usize] as usize] += 1;
        }
        let (mut bodies_at, mut eqs_at) = (0u32, 0u32);
        for k in 0..islands {
            let (nb, ne) = (self.counts[k], self.counts[islands + k]);
            self.islands[k].bodies = (bodies_at, bodies_at + nb);
            self.islands[k].eqs = (eqs_at, eqs_at + ne);
            self.counts[k] = bodies_at;
            self.counts[islands + k] = eqs_at;
            bodies_at += nb;
            eqs_at += ne;
        }
        // Place bodies; each one's local index is its offset inside its island.
        self.member_local.clear();
        self.member_local.resize(members, 0);
        self.sorted_members.clear();
        self.sorted_members.resize(members, 0);
        for k in 0..members {
            let island = self.member_island[k] as usize;
            let at = self.counts[island];
            self.counts[island] += 1;
            self.sorted_members[at as usize] = self.members[k];
            self.member_local[k] = at - self.islands[island].bodies.0;
        }
        // Place rows in their original order inside each island, so a point's three rows stay together.
        self.sorted.clear();
        self.sorted.resize(self.eqs.len(), self.eqs[0]);
        for e in 0..self.eqs.len() {
            let mut eq = self.eqs[e];
            let body = if eq.body[0] != FIXED { eq.body[0] } else { eq.body[1] };
            let island = self.member_island[self.slot[body as usize] as usize] as usize;
            self.islands[island].has_pivot |= eq.curved;
            for side in 0..2 {
                eq.local[side] = if eq.body[side] == FIXED { FIXED } else { self.member_local[self.slot[eq.body[side] as usize] as usize] };
            }
            let at = self.counts[islands + island];
            self.counts[islands + island] += 1;
            self.sorted[at as usize] = eq;
        }
        std::mem::swap(&mut self.eqs, &mut self.sorted);
        std::mem::swap(&mut self.members, &mut self.sorted_members);
        for &id in &self.members { self.slot[id] = FIXED; }
        // Keep the islands of one solve consecutive, preserving encounter order.
        self.counts.clear();
        let mut start = 0;
        for count in self.groups.sizes() {
            self.counts.push(start);
            start += count;
        }
        self.order.truncate(islands);
        for (i, island) in self.islands.iter().enumerate() {
            self.order[(self.counts[island.solve] + island.index) as usize] = i as u32;
        }
    }

    fn solve_island(&mut self, bodies: &mut Bodies, contacts: &mut Contacts, rows: &mut [Row], geometries: &[(usize, DistanceGeometry)], island: usize, gravity: Vec3) {
        let Island { bodies: (b0, b1), eqs: (e0, e1), stride, solve, index, has_pivot } = self.islands[island];
        let dt = stride as f64 / FINE;
        let dt32 = stride as f32 / 240.0;
        let g = f64::from(gravity.length());
        let gravity64 = [gravity.x, gravity.y, gravity.z].map(f64::from);
        let fall_size = [gravity.x, gravity.y, gravity.z].map(|g| f64::from(g) * f64::from(dt32)).iter().map(|x| x * x).sum::<f64>().sqrt();
        let n = (b1 - b0) as usize;
        let local = &mut self.local;
        local.clear();
        for &id in &self.members[b0 as usize..b1 as usize] {
            local.id.push(id);
            let mass = f64::from(bodies.meta[id].mass);
            local.m.push(mass);
            local.inv_m.push(f64::from(bodies.inv_mass[id]));
            local.inertia.push(mat(bodies.world_body(id).inertia));
            local.inv_inertia.push(mat(bodies.inv_inertia[id]));
            let (linear, mut spin) = (bodies.velocity.linear[id], bodies.velocity.spin[id]);
            // The first iterate is the velocity before this step's gravity and spin damping; ṽ, the target, has both
            // (MOVERS-O r1138-birth-aniso: Studio's dual-0 inertial term is ½ Δωᵀ I Δω with Δω = ω·(1 − e^(−0.0512949·dt)),
            // once per solve at its own dt, to 4-5 digits on solves 2 and 5-7).
            if let Some((_, Some(written))) = bodies.meta[id].unkicked {
                // Studio damps the written spin and then adds the angular impulse I⁻¹L; r-engine damped both. CONTACT-O
                // measure-contact/impulse-start take 1: solve 229 (240 Hz, ω 3, I⁻¹L 3) logs 17.992313 against
                // 17.99231 damp-then-add and 17.98462 add-then-damp; solve 233 (120 Hz, ω −4, I⁻¹L 9) 198.428126
                // against 198.42808 and 198.2666.
                spin += (Self::undamped_spin(bodies, id, dt32) - written) * (1.0 - (-0.051295 * dt32).exp());
            }
            local.vt.push(row6(linear, spin));
            local.v0.push(row6(Self::start_linear(bodies, id, gravity, dt32), Self::start_spin(bodies, id, dt32)));
        }
        local.v.extend_from_slice(&local.v0);
        let eqs = &mut self.eqs[e0 as usize..e1 as usize];
        Self::mark_magnitude_groups(eqs, rows);
        self.distances.clear();
        if !geometries.is_empty() {
            for (index, eq) in eqs.iter().enumerate() {
                if let Write::Distance { geometry, .. } = eq.write {
                    self.distances.push(distance::ActiveDistance::new(index, &geometries[geometry].1, eq, dt));
                }
            }
        }
        // Joint and mover rows share a block penalty: PenaltyScaling·μ̄ with μ̄ = rows / trace(J M⁻¹ Jᵀ) over the rows
        // a source emitted together for one pair (NEXTGEN-MEASURE §13: 249.99 on ball-socket, hinge, prismatic, rod,
        // motor, servo and mover rows). A block is a run of rows with the same owner and bodies.
        let mut e = 0;
        while e < eqs.len() {
            let mut end = e + 1;
            if eqs[e].joint {
                while end < eqs.len() && eqs[end].joint && eqs[end].owner == eqs[e].owner && eqs[end].body == eqs[e].body && eqs[end].block == eqs[e].block { end += 1; }
                let trace: f64 = (e..end).map(|r| Self::inverse_mass(local, &eqs[r])).sum();
                let block = if trace > 0.0 { (end - e) as f64 / trace } else { 0.0 };
                for row in &mut eqs[e..end] { row.mass = block; }
                // A soft row (an AnimationConstraint's) weighs its own effective mass, not its block's mean: Studio 0.749
                // nextgen-triage/animation-constraint-pull logs constraint_al 3057.39 on its first iterate, which the two
                // pulled rows give at 1/w = 0.2 each (3057.38) and not at the block's 3/trace = 0.175 (2672).
                for row in eqs[e..end].iter_mut().filter(|row| row.soft > 0.0) {
                    let w = Self::inverse_mass(local, row);
                    row.mass = if w > 0.0 { 1.0 / w } else { 0.0 };
                }
            }
            e = end;
        }
        // Start penalty and compliance per row (fixed for the step).
        let cold_sum = self.cold_sum;
        for eq in eqs.iter_mut().filter(|eq| !matches!(eq.kind, Kind::Force | Kind::Prescribed)) {
            let w = Self::inverse_mass(local, eq);
            let effective = if w > 0.0 { 1.0 / w } else { 0.0 };
            if eq.joint {
                // ρ = max(PenaltyScaling·μ̄, Penalty·|λ_prev|/240²) (NEXTGEN-MEASURE: hanging chains of 2 to 8 bodies, mass
                // ratios 0.01 to 100, 240 and 60 Hz), PenaltyAngular in place of Penalty on an angular row. The multiplier
                // keeps its start from `Eq::warm_start`.
                let _ = effective;
                let penalty = if eq.angular { penalty_angular() } else { PENALTY };
                eq.rho = (eq.scale * eq.mass).max(penalty * eq.lagged / (FINE * FINE)).max(1e-12);
                // A soft row's compliance is its spring-damper's (`Row::soft`) on its own effective mass.
                eq.alpha = if eq.soft > 0.0 { eq.soft * w } else { eq.joint_compliance(eq.mass, w) };
            } else {
                // A contact carries max(m·g, its lagged force); a new one the force that stops its start velocity error
                // within the step (bounces of 2 to 87 stud/s at 60 and 120 Hz fit to 1e-6). Only an approach counts: a
                // normal already separating carries its weight alone (EVENTS rebound-speed-spin, a cube leaving the floor
                // at 4.872 stud/s keeps 1.83571 after the slack 60 Hz step: Mg gives 1.8358, its separation speed added
                // 2.0654).
                let c0 = Self::jv(local, eq, &local.v0) - eq.target;
                let speed = if eq.kind == Kind::Normal { (-c0).max(0.0) } else { c0.abs() };
                if eq.kind == Kind::Normal && slack_exit() {
                    // SLACK_EXIT_ITERATE: the float32 free velocity's gain along the normal, from per-axis differences
                    // that are exact in f64, against the whole gravity step over the normal's reach.
                    let (mut gain, mut reach, mut moving) = (0.0, 0.0, 0);
                    for side in 0..2 {
                        let l = eq.local[side];
                        if l == FIXED { continue; }
                        let (vt, v0, j) = (&local.vt[l as usize], &local.v0[l as usize], &eq.j[side]);
                        reach += (j[0] * j[0] + j[1] * j[1] + j[2] * j[2]).sqrt();
                        gain += j[0] * (vt[0] - v0[0]) + j[1] * (vt[1] - v0[1]) + j[2] * (vt[2] - v0[2]);
                        moving += 1;
                    }
                    eq.exits = moving == 1 && gain > fall_size * reach;
                }
                let closing = (!cold_sum && eq.kind == Kind::Normal).then(|| Self::closing_gravity(eq, gravity64));
                let force = Self::start_force(eq, effective, speed / dt, g, closing);
                eq.force = force;
                let start = (PENALTY * force).clamp(PENALTY_FLOOR, PENALTY_MAX);
                eq.rho = (start / (FINE * FINE)).max(effective).max(1e-12);
                eq.alpha = CONTACT_COMPLIANCE * (w + eq.boundary);
            }
            eq.k = 1.0 / (1.0 / eq.rho + eq.alpha);
        }
        Self::share_tangent_penalties(eqs, local, g, dt, !cold_sum, !self.warm_tangent_shared, !self.cold_tangent_uncapped);
        self.pivots.clear();
        if has_pivot { point::Pivot::collect(&mut self.pivots, eqs, rows); }
        for pivot in &self.pivots { pivot.linearize(eqs, &local.v, dt); }
        let iterations = DUAL_ITERATIONS * stride;
        let cap = LINEAR_ITERATIONS * stride;
        if n > 2 {
            self.blocks.structure(eqs);
            self.blocks.prepare(local, eqs, n);
        }
        let coupled = eqs.iter().any(|eq| eq.local[0] != FIXED && eq.local[1] != FIXED && eq.local[0] != eq.local[1]);
        let solver = match n { _ if !coupled => trace::Solver::BlockDiagonal, 2 => trace::Solver::TwoBody, 3 => trace::Solver::Pcr, _ => trace::Solver::PcrSimd };
        let mut log = self.trace.as_mut().map(|trace| {
            let rows_listed = trace.take_rows(self.frame);
            trace::Step::new(self.frame, self.world_phase, index as usize, dt, n, eqs, &local.m, iterations, cap, rows_listed)
        });
        // An island with no body-body row (Direct_BlockDiagonal) solves each body alone; when every body is on contacts
        // only or on none, each takes Studio's float32 order (`float32`; a body with no row keeps ṽ), unless a row may
        // leave at the slack exit (SLACK_EXIT_ITERATE), which that order does not model.
        let scope = float32::scope();
        let in_float32 = (scope == float32::Scope::Islands || scope == float32::Scope::Single && n == 1)
            && !eqs.iter().any(|eq| eq.exits)
            && float32::split(eqs, n, &mut self.rows32)
            && self.rows32.iter().zip(&local.id).all(|(rows, &id)| rows.is_empty() || float32::qualifies(eqs, rows, bodies.local_inertia(id)));
        if let Some(step) = log.as_mut() { step.replay(local, eqs, &self.pivots, &self.distances, in_float32); }
        if in_float32 {
            self.forces32.clear();
            self.forces32.resize(eqs.len(), 0.0);
            if log.is_some() { self.iterates32.iter_mut().for_each(Vec::clear); }
            for (l, &id) in local.id.iter().enumerate() {
                if self.rows32[l].is_empty() {
                    local.v[l] = local.vt[l];
                    continue;
                }
                let body = float32::Body32 { m: 1.0 / bodies.inv_mass[id], inv_m: bodies.inv_mass[id], inertia: bodies.world_body(id).inertia,
                    principal: float32::principal(bodies.local_inertia(id)), rot: Mat3::from_quat(bodies.rot[id]),
                    vt: local.vt[l].map(|x| x as f32), v0: local.v0[l].map(|x| x as f32), g: gravity.length(),
                    cold: !cold_sum,
                    warm: !self.warm_tangent_shared,
                    cold_cap: !self.cold_tangent_uncapped };
                let record = if log.is_some() { self.iterates32.resize_with(n.max(l + 1), Vec::new); self.iterates32[l].clear(); Some(&mut self.iterates32[l]) } else { None };
                local.v[l] = float32::solve(eqs, &self.rows32[l], &body, stride, &mut self.forces32, record).map(f64::from);
            }
            // The solver trace: each recorded iterate's objective terms, as the float64 path logs them (logging only;
            // the final velocities and multipliers are put back). Studio logs every body of the solve from its velocity
            // before gravity, so a body with no row (kept at ṽ) starts there too: iteration 0's inertial term carries its
            // ½·m·(g·dt)² (the harness clock part's 3.742 at 60 Hz on drop/ball-flat-low). The AL term after is the Newton
            // step's velocity with the multipliers it was taken with, before the dual update, as Studio and the float64 path
            // log it.
            if let Some(log) = log.as_mut() {
                let (final_v, final_mu): (Vec<[f64; 6]>, Vec<f64>) = (local.v.clone(), eqs.iter().map(|eq| eq.mu).collect());
                let count = self.iterates32.iter().take(n).map(Vec::len).max().unwrap_or(0);
                // Iterate `kv`'s velocities and iterate `kmu`'s multipliers.
                let set = |kv: usize, kmu: usize, local: &mut Local, eqs: &mut [Eq], iterates: &[Vec<float32::Iterate>], rows32: &[Vec<usize>]| {
                    for (l, rows) in rows32.iter().enumerate().take(n) {
                        if rows.is_empty() {
                            local.v[l] = if kv == 0 { local.v0[l] } else { final_v[l] };
                            continue;
                        }
                        let Some(record) = iterates.get(l) else { continue };
                        let at = |k: usize| record.get(k.min(record.len().saturating_sub(1)));
                        if let Some((v, _)) = at(kv) { local.v[l] = v.map(f64::from); }
                        if let Some((_, lams)) = at(kmu) { for (&e, &lam) in rows.iter().zip(lams) { eqs[e].mu = f64::from(lam) * dt; } }
                    }
                };
                for k in 0..count.saturating_sub(1) {
                    set(k, k, local, eqs, &self.iterates32, &self.rows32);
                    let before = Self::objective(local, eqs, &local.v, dt);
                    let stats = Self::kkt(local, eqs, dt);
                    set(k + 1, k, local, eqs, &self.iterates32, &self.rows32);
                    let after = Self::objective(local, eqs, &local.v, dt);
                    let error = eqs.iter().filter(|eq| eq.kind != Kind::TangentSecond && eq.kind != Kind::Tangent)
                        .map(|eq| (Self::jv(local, eq, &local.v) - eq.target).abs() * dt).fold(0.0, f64::max);
                    log.iteration(k, stats, (0, 0.0, 0.0), trace::Solver::BlockDiagonal, before, after, error);
                    set(k + 1, k + 1, local, eqs, &self.iterates32, &self.rows32);
                    log.row_state(local, eqs);
                }
                local.v.clone_from(&final_v);
                for (eq, mu) in eqs.iter_mut().zip(final_mu) { eq.mu = mu; }
            }
        }
        for distance in &self.distances { distance.update(local, eqs, dt); }
        let exits = eqs.iter().any(|eq| eq.exits);
        for iteration in 0..if in_float32 { 0 } else { iterations } {
            if exits && iteration == SLACK_EXIT_ITERATE {
                for eq in eqs.iter_mut().filter(|eq| eq.exits) {
                    eq.left = eq.mu - eq.k * (Self::jv(local, eq, &local.v) - eq.target + eq.alpha * eq.mu) <= 0.0;
                }
            }
            let before = log.as_ref().map(|_| Self::objective(local, eqs, &local.v, dt));
            let stats = log.as_ref().map(|_| Self::kkt(local, eqs, dt));
            // One Newton step per dual iteration, from the previous iterate. A slack unilateral row keeps its penalty in
            // the matrix and only loses its force, so a body leaving a warm contact moves a fraction μ/(μ+K) of the way
            // per iteration (NEXTGEN-MEASURE round 4: a leaving ball's push 3.27·r^28 = 0.797101 measured exactly).
            let linear_stats = Self::newton(local, eqs, &self.distances, &mut self.grad, &mut self.delta, &mut self.dense, &mut self.diag, &mut self.pcr, &mut self.blocks, n, cap, &self.pivots, dt, &[]);
            let cut = point::Pivot::limit_step(&self.pivots, eqs, &self.grad, &mut self.delta, dt);
            // A distance row limits the whole island step, including contacts sharing that island.
            let fraction = distance::step_fraction(&self.distances, eqs, &self.grad, &self.delta, dt);
            if fraction == 0.0 {
                self.delta.fill(0.0);
            } else if fraction != 1.0 {
                for d in &mut self.delta { *d *= fraction; }
            }
            for (v, delta) in local.v.iter_mut().zip(self.delta.chunks_exact(6)) {
                for (x, d) in v.iter_mut().zip(delta) { *x += d; }
            }
            for pivot in &self.pivots { pivot.linearize(eqs, &local.v, dt); }
            for distance in &self.distances { distance.update(local, eqs, dt); }
            // Studio logs an iteration's terms after the Newton step and before the dual update, so its AL term after uses the
            // multipliers the step was taken with (measure-constraints/loaded-winch: dual 0 after 0.0472 is a third of dual 1's
            // before, 0.1415, as ½k·c² is of 1.5k·c² from μ = 0); the next iteration's before has the updated multipliers.
            let after = log.as_ref().map(|_| Self::objective(local, eqs, &local.v, dt));
            // A cut step keeps its multipliers (point::dual_after_cut).
            if !cut || point::dual_after_cut() { Self::dual_update(local, eqs, PENALTY_MAX * dt); }
            if let (Some(log), Some(before), Some(stats), Some(after)) = (log.as_mut(), before, stats, after) {
                let error = eqs.iter().filter(|eq| eq.kind != Kind::TangentSecond && eq.kind != Kind::Tangent)
                    .map(|eq| (Self::jv(local, eq, &local.v) - eq.target).abs() * dt).fold(0.0, f64::max);
                log.iteration(iteration, stats, linear_stats, solver, before, after, error);
                log.row_state(local, eqs);
            }
        }
        for pivot in &self.pivots { pivot.restore(eqs, rows); }
        for distance in &self.distances { distance.restore(eqs); }
        // Position stage: one Newton step from no displacement, mass^0.3 weights, the measured stiffness per row.
        let mut position = vec![[0.0f64; 6]; 0];
        let mut correction32 = None;
        let any_shift = eqs.iter().any(|eq| eq.shift != 0.0 || eq.positional || (!eq.joint && eq.kind == Kind::Normal));
        // The local index of the body Studio numbers first in a two-body island (body::Rank), for Direct_TwoBody's order.
        let ranked = usize::from(n == 2 && !bodies.meta[local.id[0]].rank.before(&bodies.meta[local.id[1]].rank));
        if any_shift {
            // A float32 island's position stage takes Studio's float32 order too (`float32::position`).
            let pose32: Option<Vec<float32::Pose32>> = (in_float32 && float32::position_on()).then(|| local.id.iter().map(|&id| float32::Pose32 {
                m: 1.0 / bodies.inv_mass[id], principal: float32::principal(bodies.local_inertia(id)), rot: Mat3::from_quat(bodies.rot[id]),
                inertia: bodies.world_body(id).inertia }).collect());
            (position, correction32) = Self::position_stage(local, eqs, g, dt, &mut self.grad, &mut self.delta, &mut self.dense, &mut self.diag, &mut self.pcr, &mut self.blocks, n, cap, ranked, pose32.as_deref());
            if let Some(log) = log.as_mut() { log.position(local, eqs, &position, dt); }
        } else if let Some(log) = log.as_mut() {
            // Studio logs a position stage on every step, an empty one where nothing moves (all 31 traced scenes in
            // harness-scale/traces, e.g. a lone spring or a slack rope); with nothing to shift its terms are all 0.
            log.position(local, eqs, &vec![[0.0; 6]; n], dt);
        }
        // Write back. A solved velocity is the inertial velocity ṽ (gravity included) plus the solve's change, each in
        // float32: v = f32(ṽ) + f32(v − ṽ), so the change is rounded at ṽ's scale. Studio's lanes fit to the last digit
        // where f32(v) misses: bounce/custom-inelastic f21 −0.0686722 (f32(v) −0.0686699), solver-probes/bounce e0-h5
        // f14 −0.0482330 (−0.0482325), measure-contact/rebound-grid e1_1_1 f4 −0.0319996 (−0.0320000), rebound-cutoff
        // e = 0.01 and 0.1 at 32 to 128 stud/s (1.1507263, not 1.1507201), and the resting creep: −0.00327324867 at
        // 60 Hz (−0.00327326996), −0.000818312168 on a 240 Hz step from rest. The base must be ṽ: the step's start
        // velocity gives the same impacts but not the creep (CONTACT-O rule 1).
        for (l, &id) in local.id.iter().enumerate() {
            let (v, vt) = (local.v[l], local.vt[l]);
            let v: [f32; 6] = std::array::from_fn(|c| vt[c] as f32 + (v[c] - vt[c]) as f32);
            bodies.velocity.linear[id] = Vec3::new(v[0], v[1], v[2]);
            bodies.velocity.spin[id] = Vec3::new(v[3], v[4], v[5]);
            if let Some(c) = correction32.as_ref().and_then(|c: &Vec<[f32; 6]>| c.get(l)) {
                bodies.correction.linear[id] = Vec3::new(c[0], c[1], c[2]);
                bodies.correction.spin[id] = Vec3::new(c[3], c[4], c[5]);
            } else if let Some(dx) = position.get(l) {
                bodies.correction.linear[id] = Vec3::new((dx[0] / dt) as f32, (dx[1] / dt) as f32, (dx[2] / dt) as f32);
                bodies.correction.spin[id] = Vec3::new((dx[3] / dt) as f32, (dx[4] / dt) as f32, (dx[5] / dt) as f32);
            }
        }
        for e in 0..eqs.len() {
            match eqs[e].write {
                Write::Point { pair, point, t1, t2 } => {
                    let cache = &mut contacts.current[pair as usize].1;
                    let impulse = &mut cache.points[point as usize];
                    if in_float32 {
                        impulse.normal = self.forces32[e];
                        impulse.tangent = t1 * self.forces32[e + 1] + t2 * self.forces32[e + 2];
                        impulse.basis = [self.forces32[e + 1], self.forces32[e + 2]];
                        continue;
                    }
                    impulse.normal = (eqs[e].mu / dt) as f32;
                    let (a, b) = (eqs.get(e + 1).map_or(0.0, |t| t.mu), eqs.get(e + 2).map_or(0.0, |t| t.mu));
                    impulse.tangent = (t1 * a as f32 + t2 * b as f32) / dt32;
                    impulse.basis = [a as f32 / dt32, b as f32 / dt32];
                }
                Write::Row(index) | Write::Distance { row: index, .. } => {
                    let row = &mut rows[index as usize];
                    row.impulse = (eqs[e].sign * eqs[e].mu) as f32;
                    if row.warm_start_normal { row.impulse_dt = dt32; }
                }
                Write::None => {}
            }
        }
        if let Some(log) = log && let Some(trace) = &mut self.trace {
            // A body with no pair, row or connection (not `near`) rides in the block-diagonal island at its velocity from
            // the frame's start: r-engine gives it the frame's gravity at the free-flight finish, while Studio integrates it on
            // every step. The step's end logs it as Studio does, with gravity through this step (logging only). Studio
            // 0.749 fuzz/block-contact-221, the harness's birth witness at 15 stud/s and g 10: step end max_speed
            // 15.0000579 on the frame's first 240 Hz solve and 15.0009259 on its fourth, where r-engine logged 15. Only a body
            // prepared at the frame's start whose clock starts a step there: its frame-start velocity is then the velocity
            // at the frame's first step. A coarse body off its grid at the frame's start already carries gravity through
            // its first start in the frame (free flight gives a straddling step's gravity to the earlier frame), and one
            // prepared mid-frame starts later, so neither is adjusted.
            let flown = (self.substep + stride) as f64 / FINE;
            for (l, &id) in local.id.iter().enumerate() {
                let meta = &bodies.meta[id];
                if meta.near || meta.through != 0 || meta.clock().starting(self.frame_first).is_none() { continue; }
                for (v, g) in local.v[l].iter_mut().zip(gravity64) { *v += g * flown; }
            }
            trace.write(log.finish(local, &position, dt), self.solves + solve as u64);
        }
    }

    /// The force a contact row's start penalty is sized by: max(m·g, F), F its lagged force once it has one. A cold
    /// contact (no lagged force yet) takes F = m_eff·(g_c + v/dt): the force that stops its approach v within the step
    /// after gravity's share g_c along its normal (`closing`, see closing_gravity), m_eff the point's effective mass.
    /// `closing` None keeps the older cold sum m·g + m_eff·v/dt (R_ENGINE_COLD_CONTACT=0, or a tangent row).
    fn start_force(eq: &Eq, effective: f64, approach: f64, g: f64, closing: Option<f64>) -> f64 {
        if eq.lagged > 0.0 { return (eq.mass * g).max(eq.lagged); }
        match closing {
            Some(g_c) => (eq.mass * g).max(effective * (g_c + approach)),
            None => eq.mass * g + effective * approach,
        }
    }

    /// How fast gravity closes a contact along its normal: the sum of −g·n̂ over its solved ends, n̂ the direction its
    /// normal pushes that end. g on a floor, 0 on a wall or between two free bodies, −g under a ceiling.
    fn closing_gravity(eq: &Eq, gravity: [f64; 3]) -> f64 {
        (0..2).filter(|&side| eq.local[side] != FIXED).map(|side| {
            let j = &eq.j[side];
            let length = (j[0] * j[0] + j[1] * j[1] + j[2] * j[2]).sqrt();
            if length > 0.0 { -(gravity[0] * j[0] + gravity[1] * j[1] + gravity[2] * j[2]) / length } else { 0.0 }
        }).sum()
    }

    /// A contact point's two tangent rows take one penalty sized like a contact's, by the friction force the pair
    /// carried last step: ρ_t = max(min(Penalty·max(m·|g|, |F_t|), PenaltyMax)/240², 1/w_t), F_t the pair's warm start
    /// over dt (none on a cold contact), m the normal's mass (r-engine's lighter-end mass), 1/w_t the tangent row's own
    /// effective mass; PenaltyMax caps it as it caps the normal's start penalty, PenaltyMin does not floor it. The cap
    /// binds only above m·g or |F_t| = PenaltyMax/Penalty ≈ 1.33e6 (a 21-stud plastic cube's weight). Studio 0.749
    /// traces at world phase 3 of a 28-stud cube (mass 15366, m·g 3.0e6, μ 0.4), offline replays of r-engine's dumped solves
    /// (FRICTION-O fit/heavy.mjs, worst relative gap of the inertial term over the 28 rounds): written across the floor
    /// (fo-probe/heavy-slide), its 34 warm solves 1.2e-2 uncapped -> 3.2e-7 capped; landing from 0.5 stud above at −20
    /// stud/s (fo-probe/heavy-land), its 32 warm solves 2.9e-2 -> 3.9e-7. A 15-stud cube under the cap matches to 5e-7
    /// either way. On the board the warm cap moves only heavy-body drops, drop/cornerwedge-flat-high 4.6e-3 -> 1.3e-4
    /// stud against 8.9e-4 with the rule off. Each row takes its stiffness from it with its own compliance: k_t =
    /// 1/(1/ρ_t + α_t). A contact under its weight gets its normal's weight-sized ρ that way. FRICTION-O t7b b02 (ball
    /// r 1, μ 0.2, written to 20 stud/s): the first sliding step's AL term before the Newton step is ½·k_t·c² =
    /// 2121.226 with α_t = 1.001e-3·(1/m + r²/I), not ½·k_n·c² = 2134.75; every later iteration's AL term matches to
    /// 3e-7. FRICTION-O t8 (a resting 3x1x2 box written to 0.5 stud/s, sticking): the four corners' AL term gives k =
    /// 15.24157 along x and 15.18550 along z, each row's own 15.24148 and 15.18534 (the normal's would be 15.09269).
    /// Only a contact normal followed by its own tangent pair shares: a one-sided joint row is a `Normal` too. 
    ///
    /// A cold contact (its normal has no lagged force) is the exception: its normal's ρ is sized by the impact, its
    /// tangents by the weight alone, ρ_t = max(min(Penalty·m·|g|, PenaltyMax)/240², 1/w_t). m is the normal's mass,
    /// r-engine's lighter-end mass, measured; 1/w_t is the tangent row's own effective mass, computed once per step here,
    /// when the rows are prepared. Studio 0.749 solver traces at world phase 3 (FRICTION-O fo-probe, worst relative gap
    /// of the impact solve's inertial term over every iterate, R_ENGINE_COLD_CONTACT=0 -> on, which switches both halves of
    /// the cold law): a cube freed and written into the floor 2.2e-1 -> 2.5e-6, with bounce 0 2.7e-1 -> 3.1e-6, over a
    /// gap 2.1e-1 -> 1.4e-6, sliding in 5.6e-2 -> 2.5e-7, into a wall 2.2e-2 -> 1.1e-7, at zero gravity 5.3e-1 ->
    /// 1.2e-6. What decided this half: gravity along n instead of |g| misses the wall by 1.0e-1; without the 1/w_t
    /// floor zero gravity misses by 0.53 (no fixed ρ_t gets under 1.8e-2); for two free bodies the sum, the heavier end
    /// and the reduced mass miss by 1.3e-3, 1.1e-3 and 6.0e-4, the lighter end by 2.9e-7. `cold` false
    /// (R_ENGINE_COLD_CONTACT=0) shares the normal's ρ on a cold contact too. PenaltyMax caps this half as well: on the
    /// heavy cube's cold solve Studio has ρ_t = ρ_n = 1e9/240² = 17361.1, where Penalty·m·|g|/240² is 39256.3; capping
    /// it takes heavy-slide's cold solve 1.5e-4 -> 2.0e-7 and heavy-land's 7.2e-3 -> 1.8e-7. `cold_cap` false
    /// (R_ENGINE_COLD_TANGENT_CAP=0) leaves it uncapped. 
    ///
    /// A warm contact's tangents are sized by their own lagged force too, not the normal's: a contact pressed harder
    /// than its weight (an impact's second step, a stack) gets its normal ρ from the lagged normal force and its tangent
    /// ρ from the lagged friction force, floored at the weight. Studio 0.749 traces at world phase 3, offline replays of
    /// r-engine's dumped solves (FRICTION-O fit/multi.mjs, worst relative gap of the inertial term over every iterate, 23
    /// traced probes): fo-probe/impact-launch-e0's first warm solve after the impact (sliding, lagged normal 5816 against
    /// m·g 662, friction 2326) 4.8e-3 -> 9.9e-6, which Studio's iterates pin on the start of the friction multiplier
    /// against the curvature; fo-probe/cold-pair-drop f11 (a cube resting on a dropped plate, sticking) 1.9e-2 -> 7.4e-5,
    /// where friction·(lagged normal) gives 2.4e-3. Without the m·g floor the weight-sized solves of those probes miss
    /// by up to 0.4. `warm` false (R_ENGINE_WARM_TANGENT_RHO=0) shares the normal's ρ on a warm contact.
    fn share_tangent_penalties(eqs: &mut [Eq], local: &Local, g: f64, dt: f64, cold: bool, warm: bool, cold_cap: bool) {
        for e in 0..eqs.len() {
            if eqs[e].kind == Kind::Normal && !eqs[e].joint && e + 2 < eqs.len() && eqs[e + 1].kind == Kind::Tangent && eqs[e + 2].kind == Kind::TangentSecond {
                let normal = eqs[e];
                let own = if normal.lagged == 0.0 { cold } else { warm };
                let carried = if normal.lagged == 0.0 { 0.0 } else { eqs[e + 1].mu.hypot(eqs[e + 2].mu) / dt };
                for row in &mut eqs[e + 1..e + 3] {
                    let rho = if own {
                        let w = Self::inverse_mass(local, row);
                        // Both are capped at PenaltyMax like the normal's start penalty (see above). The cap is
                        // appended to each branch's own expression, so a contact under it rounds exactly as before.
                        let penalty = if normal.lagged == 0.0 {
                            let weight = PENALTY * normal.mass * g;
                            if cold_cap { weight.min(PENALTY_MAX) } else { weight }
                        } else {
                            (PENALTY * (normal.mass * g).max(carried)).min(PENALTY_MAX)
                        };
                        (penalty / (FINE * FINE)).max(if w > 0.0 { 1.0 / w } else { 0.0 }).max(1e-12)
                    } else {
                        normal.rho
                    };
                    row.k = 1.0 / (1.0 / rho + row.alpha);
                    row.rho = rho;
                }
            }
        }
    }

    fn inverse_mass(local: &Local, eq: &Eq) -> f64 {
        let mut w = 0.0;
        for side in 0..2 {
            let l = eq.local[side];
            if l == FIXED { continue; }
            let l = l as usize;
            let j = &eq.j[side];
            w += local.inv_m[l] * (j[0] * j[0] + j[1] * j[1] + j[2] * j[2]);
            let a = mul3(&local.inv_inertia[l], [j[3], j[4], j[5]]);
            w += a[0] * j[3] + a[1] * j[4] + a[2] * j[5];
        }
        w
    }

    #[inline]
    fn jv(_local: &Local, eq: &Eq, v: &[[f64; 6]]) -> f64 {
        let mut s = 0.0;
        for side in 0..2 {
            if eq.local[side] != FIXED { s += dot6(&eq.j[side], &v[eq.local[side] as usize]); }
        }
        s
    }

    fn mark_magnitude_groups(eqs: &mut [Eq], rows: &[Row]) {
        for i in 0..eqs.len() {
            let Write::Row(first) = eqs[i].write else { continue };
            let width = rows[first as usize].magnitude_axes;
            if width < 2 { continue; }
            let Some(group) = eqs.get(i..i + usize::from(width)) else { continue };
            // Cadence, invalid Jacobians and fixed endpoints may filter rows before island partition.
            if group.iter().enumerate().all(|(offset, eq)| eq.kind == Kind::Bounded
                && matches!(eq.write, Write::Row(index) if index as usize == first as usize + offset)) {
                eqs[i].magnitude_axes = width;
            }
        }
    }

    /// A magnitude-limited drive has one impulse radius over its orthogonal axes.
    /// Both Newton and the multiplier update project the same trial impulse onto that ball.
    fn project_magnitude(local: &Local, group: &[Eq]) -> ([f64; 3], f64) {
        let mut trial = [0.0; 3];
        for (component, eq) in trial.iter_mut().zip(group) {
            let c = Self::jv(local, eq, &local.v) - eq.target + eq.alpha * eq.mu;
            *component = eq.mu - eq.k * c;
        }
        let norm = trial.iter().map(|p| p * p).sum::<f64>().sqrt();
        let bound = group[0].hi;
        let scale = if norm > bound { bound / norm } else { 1.0 };
        (trial.map(|p| p * scale), scale)
    }

    /// Evaluate each row at the current velocities: its impulse and its Hessian weight, for the active set.
    fn evaluate(local: &Local, eqs: &mut [Eq], dt: f64) {
        let mut e = 0;
        while e < eqs.len() {
            let width = usize::from(eqs[e].magnitude_axes);
            if width > 1 {
                let group = &mut eqs[e..e + width];
                let (impulse, scale) = Self::project_magnitude(local, group);
                for (eq, p) in group.iter_mut().zip(impulse) {
                    eq.p = p;
                    eq.h = [eq.k * scale, 0.0, 0.0];
                }
                e += width;
                continue;
            }
            match eqs[e].kind {
                Kind::Normal | Kind::Bounded => {
                    let eq = &mut eqs[e];
                    if eq.left { (eq.p, eq.h) = (0.0, [0.0; 3]); e += 1; continue; }
                    let c = Self::jv(local, eq, &local.v) - eq.target + eq.alpha * eq.mu;
                    let y = eq.mu - eq.k * c;
                    if eq.kind == Kind::Normal && (eq.hi == f64::INFINITY || y <= eq.hi) {
                        eq.p = y.max(0.0);
                        eq.h = [eq.k, 0.0, 0.0];
                    } else if y > eq.lo && y < eq.hi {
                        eq.p = y; eq.h = [eq.k, 0.0, 0.0];
                    } else {
                        // A saturated bound enters the Newton step as a quadratic of stiffness k·|bound|/|y|, re-weighted
                        // every iteration (NEXTGEN-MEASURE §13: friction, MaxForce movers, hinge motors).
                        let bound = y.clamp(eq.lo, eq.hi);
                        eq.p = bound;
                        let weight = if bound != 0.0 && bound.signum() == y.signum() { eq.k * bound.abs() / y.abs() } else { 0.0 };
                        eq.h = [weight, 0.0, 0.0];
                    }
                    e += 1;
                }
                Kind::Tangent => {
                    // Isotropic friction disc of radius μ·p_n (spec §12.2; a belt parcel's first impact gives vx/(Jn/m) =
                    // 0.5500001 for μ 0.55), with p_n the normal's impulse at the current velocities, just evaluated, not
                    // its multiplier from the last dual update. FRICTION-O t7b: a ball written to 20 stud/s on μ 0.5 at
                    // 240 Hz (7 iterations) leaves its first step at speed 19.5916595 and spin 1.02070749 against Roblox's
                    // 19.5916596 and 1.02070761; the multiplier's disc gives 19.5916576 and 1.02070916.
                    let normal = if e > 0 && eqs[e - 1].kind == Kind::Normal { Some(eqs[e - 1]) } else { None };
                    // A ControllerManager walk's disc carries the stand force as Studio stores it, float32 over the
                    // float32 step: f32(p_n/h32)·h32 with h32 = f32(dt), 549.3599854 for ground-walk-stop's 2.8-mass
                    // root at 60 Hz, where float64 p_n/dt gives 549.3600464. Offline this gives ground-walk-stop and
                    // sensor-step-walk f5 vx 4.32457495 as Studio does (4.32457542 in float64). Fitted at 60 Hz only.
                    // Off with R_ENGINE_CONTROLLER_DISC_F32=0.
                    let h32 = f64::from(dt as f32);
                    let bound = normal.map_or(0.0, |n| if n.joint && controller_disc_f32() {
                        n.friction * (f64::from((n.p / h32) as f32) * h32)
                    } else { n.friction * n.p });
                    let (c1, c2) = (Self::jv(local, &eqs[e], &local.v) - eqs[e].target + eqs[e].alpha * eqs[e].mu,
                        Self::jv(local, &eqs[e + 1], &local.v) - eqs[e + 1].target + eqs[e + 1].alpha * eqs[e + 1].mu);
                    let k = [eqs[e].k, eqs[e + 1].k];
                    let y = [eqs[e].mu - k[0] * c1, eqs[e + 1].mu - k[1] * c2];
                    let size = y[0].hypot(y[1]);
                    // The stick test comes first, so a pair with no trial impulse sticks even at a zero disc and keeps its
                    // stiffness: a cold contact under a body at rest resists slipping from the first Newton step. FRICTION-O
                    // t10/t11, a 2-stud box born resting on a 25° slab: Roblox's seven iterates of the first solve (inertial
                    // term after the first 2.15663, AL 0.711833 before the second) are reproduced to 6 digits at μ 0.5
                    // and 0.3 this way, and the inertial terms at μ 0; a free pair gives 1.81845 and 6.28762.
                    if eqs[e].joint && bound <= 0.0 {
                        // A ControllerManager's walk (`Row::tangent`) has no stick test: a slack stand row gives it no
                        // force and no stiffness.
                        eqs[e].p = 0.0; eqs[e + 1].p = 0.0; eqs[e].h = [0.0; 3];
                    } else if size <= bound {
                        eqs[e].p = y[0]; eqs[e + 1].p = y[1]; eqs[e].h = [k[0], 0.0, k[1]];
                    } else if bound <= 0.0 {
                        eqs[e].p = 0.0; eqs[e + 1].p = 0.0; eqs[e].h = [0.0; 3];
                    } else {
                        // Sliding: the impulse is the bound along y, with each row's curvature k·bound/|y| (not the
                        // projection's exact Jacobian, whose zero curvature along the slip makes a box on a 20° incline
                        // tip back and forth between iterations). This converges to Roblox's incline creep (-0.00104,
                        // -0.00365) stud/s and spin 0.00112 rad/s and to the sliding box's spin -0.000654 rad/s.
                        let s = bound / size;
                        eqs[e].p = y[0] * s; eqs[e + 1].p = y[1] * s;
                        eqs[e].h = [k[0] * s, 0.0, k[1] * s];
                    }
                    eqs[e + 1].h = [0.0; 3];
                    e += 2;
                }
                Kind::Force => {
                    let eq = &mut eqs[e];
                    let free = -(eq.alpha + eq.k * (Self::jv(local, eq, &local.v) - eq.target));
                    // A saturated force is flat: its full bound with no curvature, so each dual iteration's Newton step
                    // applies ±MaxForce·h from the force at the previous iterate, and a stiff or damped row can flip side
                    // every iteration and end on whichever bound the 28th takes. CONSTRAINTS-B-O zz-probe spring-{sat64,
                    // sat20,soft64} (Studio 0.749, 2 takes each, 60 frames): this rule gives every frame's axial Δv to
                    // 1e-6, the bang-bang frames and the interior ones; the old curvature k·hi/|f| settled inside.
                    if free.abs() <= eq.hi { eq.p = free; eq.h = [eq.k, 0.0, 0.0]; }
                    else if force_flat_off() { eq.p = free.signum() * eq.hi; eq.h = [eq.k * eq.hi / free.abs(), 0.0, 0.0]; }
                    else { eq.p = free.signum() * eq.hi; eq.h = [0.0; 3]; }
                    e += 1;
                }
                Kind::Prescribed => {
                    let eq = &mut eqs[e];
                    eq.p = eq.lo;
                    eq.h = [0.0; 3];
                    e += 1;
                }
                Kind::TangentSecond => e += 1,
            }
        }
    }

    /// One Newton step on the augmented-Lagrangian subproblem at the current velocities: delta = −H⁻¹·gradient.
    /// Returns the linear iterations, the linear residual and the mass-normalised gradient norm.
    #[allow(clippy::too_many_arguments)]
    fn newton(local: &Local, eqs: &mut [Eq], distances: &[distance::ActiveDistance], grad: &mut Vec<f64>, delta: &mut Vec<f64>, dense: &mut Vec<f64>, diag: &mut Vec<f64>,
        pcr: &mut linear::Pcr, blocks: &mut Blocks, n: usize, cap: usize, pivots: &[point::Pivot], dt: f64, extra: &[(usize, [f64; 6])]) -> (usize, f64, f64) {
        Self::evaluate(local, eqs, dt);
        let dof = 6 * n;
        grad.clear();
        grad.resize(dof, 0.0);
        for l in 0..n {
            let (v, vt) = (&local.v[l], &local.vt[l]);
            for c in 0..3 { grad[6 * l + c] = local.m[l] * (v[c] - vt[c]); }
            let w = [v[3] - vt[3], v[4] - vt[4], v[5] - vt[5]];
            let iw = mul3(&local.inertia[l], w);
            for c in 0..3 { grad[6 * l + 3 + c] = iw[c]; }
        }
        for eq in eqs.iter() {
            if eq.p == 0.0 { continue; }
            for side in 0..2 {
                if eq.local[side] == FIXED { continue; }
                let l = eq.local[side] as usize;
                for c in 0..6 { grad[6 * l + c] -= eq.j[side][c] * eq.p; }
            }
        }
        let mut gradient = 0.0;
        for l in 0..n {
            for c in 0..3 { gradient += (grad[6 * l + c] * local.inv_m[l]).powi(2); }
            let a = mul3(&local.inv_inertia[l], [grad[6 * l + 3], grad[6 * l + 4], grad[6 * l + 5]]);
            gradient += a[0] * a[0] + a[1] * a[1] + a[2] * a[2];
        }
        let gradient = gradient.sqrt();
        delta.clear();
        delta.resize(dof, 0.0);
        let rhs: &mut Vec<f64> = grad;
        for x in rhs.iter_mut() { *x = -*x; }
        if n <= 2 {
            dense.clear();
            dense.resize(dof * dof, 0.0);
            for l in 0..n {
                for c in 0..3 { dense[(6 * l + c) * dof + 6 * l + c] = local.m[l]; }
                let i = &local.inertia[l];
                for r in 0..3 { for c in 0..3 { dense[(6 * l + 3 + r) * dof + 6 * l + 3 + c] = i[c * 3 + r]; } }
            }
            let mut e = 0;
            while e < eqs.len() {
                let eq = &eqs[e];
                if eq.kind == Kind::Tangent {
                    let pair = [eqs[e], eqs[e + 1]];
                    let h = eq.h;
                    let weight = [[h[0], h[1]], [h[1], h[2]]];
                    for a in 0..2 { for b in 0..2 {
                        if weight[a][b] == 0.0 { continue; }
                        Self::add_outer(dense, dof, &pair[a], &pair[b], weight[a][b]);
                    } }
                    e += 2;
                    continue;
                }
                if eq.h[0] != 0.0 { Self::add_outer(dense, dof, eq, eq, eq.h[0]); }
                e += 1;
            }
            point::Pivot::add_stiffness(pivots, eqs, dt, |body, r, c, value| {
                dense[(6 * body + r) * dof + 6 * body + c] += value;
            });
            for distance in distances {
                distance.add_tension(eqs, |_, row, tension| match tension {
                    distance::Tension::Row(weight) => Self::add_outer(dense, dof, row, row, weight),
                    distance::Tension::Blocks(sums) => Self::add_sums(dense, dof, row, sums),
                });
            }
            delta.copy_from_slice(rhs);
            for (l, g) in extra {
                for (c, g) in g.iter().enumerate() { dense[(6 * l + c) * dof + 6 * l + c] += g; }
            }
            if n == 1 {
                linear::BodySolve::mode().solve(dense, delta);
            } else if !linear::cholesky(dense, delta, dof) { delta.fill(0.0); }
            return (0, 0.0, gradient);
        }
        // Block-sparse Hessian: one 6x6 block per body and per coupled pair, assembled once per Newton step, so each PCR
        // iteration costs the island's blocks rather than its rows.
        blocks.assemble(local, eqs, n);
        point::Pivot::add_stiffness(pivots, eqs, dt, |body, r, c, value| {
            blocks.diag[body][6 * r + c] += value;
        });
        for distance in distances {
            distance.add_tension(eqs, |index, row, tension| match tension {
                distance::Tension::Row(weight) => blocks.add(blocks.eq_block[index], row, row, weight),
                distance::Tension::Blocks(sums) => blocks.add_sums(blocks.eq_block[index], row, sums),
            });
        }
        for (l, g) in extra {
            for (c, g) in g.iter().enumerate() { blocks.diag[*l][7 * c] += g; }
        }
        if blocks.pairs.is_empty() {
            // No row couples two solved bodies: Roblox switches to its per-body direct solve (Direct_BlockDiagonal)
            // whatever the group's size (NEXTGEN-MEASURE round 4; CORE s33 g2_fast120).
            let method = linear::BodySolve::mode();
            for l in 0..n {
                dense.clear();
                dense.extend_from_slice(&blocks.diag[l]);
                let x = &mut delta[6 * l..6 * l + 6];
                x.copy_from_slice(&rhs[6 * l..6 * l + 6]);
                method.solve(dense, x);
            }
            return (0, 0.0, gradient);
        }
        // Block-Jacobi: each body's own 6x6 block inverted, cross terms between its linear and angular velocity included.
        // CONSTRAINTS-A, Studio 0.749 s41 hundred-link chain: the first Newton solve takes 3 PCR iterations, inertial
        // energy .0117910754 and residual .00330725618 in Roblox's trace; the block preconditioner gives 3 / .0117911 /
        // .0033058 and the scalar diagonal 8 / .0094937 / .0006934. Hanging chains, whose joints lie on the centre line,
        // can't tell the two apart (spec §12.4).
        diag.clear();
        diag.resize(36 * n, 0.0);
        for l in 0..n {
            let block = &blocks.diag[l];
            let inverse = linear::invert6(block).unwrap_or_else(|| {
                let mut scalar = [0.0; 36];
                for c in 0..6 { let d = block[c * 7]; scalar[c * 7] = if d > 0.0 { 1.0 / d } else { 0.0 }; }
                scalar
            });
            diag[36 * l..36 * l + 36].copy_from_slice(&inverse);
        }
        let stop = linear::Stop { relative: LINEAR_RELATIVE, absolute: LINEAR_ABSOLUTE, cap };
        let inverse: &[f64] = diag;
        let precondition = |r: &[f64], z: &mut [f64]| {
            for l in 0..n {
                let m = &inverse[36 * l..36 * l + 36];
                let r = &r[6 * l..6 * l + 6];
                for row in 0..6 {
                    let k = &m[6 * row..6 * row + 6];
                    z[6 * l + row] = k[0] * r[0] + k[1] * r[1] + k[2] * r[2] + k[3] * r[3] + k[4] * r[4] + k[5] * r[5];
                }
            }
        };
        let result = pcr.solve(dof, rhs, delta, stop, precondition, |x, y| blocks.product(n, x, y));
        (result.iterations, result.residual, gradient)
    }

    /// Add a row's per-end-pair blocks (`sums[a][b]`, see distance::Tension) into the dense Hessian.
    fn add_sums(dense: &mut [f64], dof: usize, row: &Eq, sums: &[[[f64; 36]; 2]; 2]) {
        for (sa, &la) in row.local.iter().enumerate() {
            if la == FIXED { continue; }
            let la = la as usize;
            for (sb, &lb) in row.local.iter().enumerate() {
                if lb == FIXED { continue; }
                let lb = lb as usize;
                for r in 0..6 {
                    let cells = &mut dense[(6 * la + r) * dof + 6 * lb..(6 * la + r) * dof + 6 * lb + 6];
                    for (cell, s) in cells.iter_mut().zip(&sums[sa][sb][6 * r..6 * r + 6]) { *cell += s; }
                }
            }
        }
    }

    fn add_outer(dense: &mut [f64], dof: usize, a: &Eq, b: &Eq, weight: f64) {
        for sa in 0..2 {
            if a.local[sa] == FIXED { continue; }
            let la = a.local[sa] as usize;
            for sb in 0..2 {
                if b.local[sb] == FIXED { continue; }
                let lb = b.local[sb] as usize;
                for r in 0..6 {
                    let x = a.j[sa][r] * weight;
                    if x == 0.0 { continue; }
                    let row = &mut dense[(6 * la + r) * dof + 6 * lb..(6 * la + r) * dof + 6 * lb + 6];
                    for (cell, j) in row.iter_mut().zip(&b.j[sb]) { *cell += x * j; }
                }
            }
        }
    }

    /// The multiplier update after each Newton step: μ ← proj(μ − k·(J v − target + α·μ)) (fitted to Roblox's logged
    /// iterates of a bounce to float32 precision; the same as λ ← K·(C + λ/ρ) in position units). A contact
    /// normal's stored impulse is then clamped to `cap`, which is PenaltyMax·dt.
    fn dual_update(local: &Local, eqs: &mut [Eq], cap: f64) {
        let mut e = 0;
        while e < eqs.len() {
            let width = usize::from(eqs[e].magnitude_axes);
            if width > 1 {
                let group = &mut eqs[e..e + width];
                let (impulse, _) = Self::project_magnitude(local, group);
                for (eq, p) in group.iter_mut().zip(impulse) { eq.mu = p; }
                e += width;
                continue;
            }
            match eqs[e].kind {
                Kind::Normal => {
                    let eq = &mut eqs[e];
                    let c = Self::jv(local, eq, &local.v) - eq.target + eq.alpha * eq.mu;
                    eq.mu = (eq.mu - eq.k * c).max(0.0).min(eq.hi);
                    if !eq.joint { eq.mu = eq.mu.min(cap); }
                    e += 1;
                }
                Kind::Bounded => {
                    let eq = &mut eqs[e];
                    let c = Self::jv(local, eq, &local.v) - eq.target + eq.alpha * eq.mu;
                    eq.mu = (eq.mu - eq.k * c).clamp(eq.lo, eq.hi);
                    e += 1;
                }
                Kind::Tangent => {
                    let bound = if e > 0 && eqs[e - 1].kind == Kind::Normal { eqs[e - 1].friction * eqs[e - 1].mu.max(0.0) } else { 0.0 };
                    let c1 = Self::jv(local, &eqs[e], &local.v) - eqs[e].target + eqs[e].alpha * eqs[e].mu;
                    let c2 = Self::jv(local, &eqs[e + 1], &local.v) - eqs[e + 1].target + eqs[e + 1].alpha * eqs[e + 1].mu;
                    let y = [eqs[e].mu - eqs[e].k * c1, eqs[e + 1].mu - eqs[e + 1].k * c2];
                    let size = y[0].hypot(y[1]);
                    let s = if size > bound && size > 0.0 { bound / size } else { 1.0 };
                    eqs[e].mu = y[0] * s;
                    eqs[e + 1].mu = y[1] * s;
                    e += 2;
                }
                Kind::Force => {
                    let eq = &mut eqs[e];
                    eq.mu = (-(eq.alpha + eq.k * (Self::jv(local, eq, &local.v) - eq.target))).clamp(eq.lo, eq.hi);
                    e += 1;
                }
                Kind::Prescribed => {
                    eqs[e].mu = eqs[e].lo;
                    e += 1;
                }
                Kind::TangentSecond => e += 1,
            }
        }
    }

    /// Roblox's logged objective terms: `½ Σ m|v − ṽ|²` and `Σ k·c·(c/2 − μ/ρ)` over the counted rows (NEXTGEN-MEASURE).
    fn objective(local: &Local, eqs: &[Eq], v: &[[f64; 6]], _dt: f64) -> (f64, f64) {
        let mut inertial = 0.0;
        for (l, (v, vt)) in v.iter().zip(&local.vt).enumerate().take(local.id.len()) {
            let d: [f64; 6] = std::array::from_fn(|c| v[c] - vt[c]);
            inertial += 0.5 * local.m[l] * (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]);
            let iw = mul3(&local.inertia[l], [d[3], d[4], d[5]]);
            inertial += 0.5 * (iw[0] * d[3] + iw[1] * d[4] + iw[2] * d[5]);
        }
        let mut al = 0.0;
        for eq in eqs {
            // An implicit force or a fixed impulse has no multiplier and no penalty (ρ stays 0), so it adds no AL term:
            // Studio logs 0 for a lone SpringConstraint's (constraint-props/spring-stop-limits-off, every solve).
            if matches!(eq.kind, Kind::Force | Kind::Prescribed) { continue; }
            // Studio leaves an engaged rod cone out of the term: measure-constraints/rod-cones solve 509 (five cones
            // pushing back, μ 0.06 to 18.5) logs 8.90518e-5, -8.90417e-5, -4.21888e-9 after its first three Newton steps,
            // and r-engine's rod length rows alone give 8.90511e-5, -8.90410e-5, -4.21874e-9 (with the cones 0.0179).
            if eq.logged == Logged::RodCone { continue; }
            let c = Self::jv(local, eq, v) - eq.target;
            if eq.kind == Kind::Normal && c - eq.mu / eq.rho >= 0.0 && eq.mu == 0.0 { continue; }
            if (eq.kind == Kind::Tangent || eq.kind == Kind::TangentSecond) && eq.mu == 0.0 && c == 0.0 { continue; }
            al += eq.k * c * (0.5 * c - eq.mu / eq.rho);
        }
        (inertial, al)
    }

    /// Stationarity `|(v − ṽ) − M⁻¹ Σ Jᵀμ|` and feasibility `max |J v − t + αμ|·dt` at the start of an iteration.
    fn kkt(local: &Local, eqs: &[Eq], dt: f64) -> (f64, f64) {
        let n = local.id.len();
        let mut force = vec![[0.0f64; 6]; n];
        let mut feasibility = 0.0f64;
        for eq in eqs {
            // An implicit force acts with its value at this iterate and has nothing to satisfy, so it adds no feasibility
            // (Studio 0.749, constraint-props/spring-stop-limits-off: stationarity 2.30866218 at solve 120's dual 0 is
            // gravity less the spring's force at v, and feasibility is 0 every solve). A fixed impulse is its bound.
            let mu = match eq.kind {
                Kind::Force => (-(eq.alpha + eq.k * (Self::jv(local, eq, &local.v) - eq.target))).clamp(eq.lo, eq.hi),
                Kind::Prescribed => eq.lo,
                _ => eq.mu,
            };
            for side in 0..2 {
                if eq.local[side] == FIXED { continue; }
                let l = eq.local[side] as usize;
                for c in 0..6 { force[l][c] += eq.j[side][c] * mu; }
            }
            if matches!(eq.kind, Kind::Force | Kind::Prescribed) { continue; }
            let c = Self::jv(local, eq, &local.v) - eq.target + eq.alpha * eq.mu;
            if eq.kind == Kind::Normal && c > 0.0 { continue; }
            // A bounded row held at its bound by a residual pushing past it is satisfied: the dual update keeps it there.
            // Studio leaves it out (nextgen-mech-games/bridge-hanger-loss solve 0: its 12 hinge friction rows at their
            // bound gave r-engine 4.3e-3, Studio 3e-12).
            if eq.kind == Kind::Bounded && ((eq.mu <= eq.lo && c > 0.0) || (eq.mu >= eq.hi && c < 0.0)) { continue; }
            feasibility = feasibility.max(c.abs() * dt);
        }
        let mut stationarity = 0.0f64;
        for (l, f) in force.iter().enumerate().take(n) {
            let a = mul3(&local.inv_inertia[l], [f[3], f[4], f[5]]);
            let response = [f[0] * local.inv_m[l], f[1] * local.inv_m[l], f[2] * local.inv_m[l], a[0], a[1], a[2]];
            for ((v, vt), r) in local.v[l].iter().zip(&local.vt[l]).zip(response) { stationarity = stationarity.max((v - vt - r).abs()); }
        }
        (stationarity, feasibility)
    }

    /// The position stage (spec §5.4, §6): `Δx = (W + Σ K·JᵀJ)⁻¹ Σ K·J·shift`, W = m^0.3 per body. Returns the
    /// displacements, and for a float32 Direct_TwoBody solve the correction velocities to write as they are.
    #[allow(clippy::too_many_arguments)]
    fn position_stage(local: &Local, eqs: &mut [Eq], g: f64, dt: f64, grad: &mut Vec<f64>, delta: &mut Vec<f64>, dense: &mut Vec<f64>,
        diag: &mut Vec<f64>, pcr: &mut linear::Pcr, blocks: &mut Blocks, n: usize, cap: usize, ranked: usize,
        pose32: Option<&[float32::Pose32]>) -> (Vec<[f64; 6]>, Option<Vec<[f32; 6]>>) {
        // Position weights stand in for the masses: a local copy with W in place of M.
        let mut weights = Local::default();
        for l in 0..n {
            let m = local.m[l];
            let a = m.powf(POSITION_EXPONENT);
            weights.id.push(local.id[l]);
            weights.m.push(a);
            weights.inv_m.push(1.0 / a);
            let scale = a * POSITION_ANGULAR / m;
            weights.inertia.push(local.inertia[l].map(|x| x * scale));
            weights.inv_inertia.push(local.inv_inertia[l].map(|x| x / scale));
            weights.vt.push([0.0; 6]);
            weights.v.push([0.0; 6]);
        }
        // Rows: each position target as a bilateral (joints, friction) or pushing (contact normals) row with no multiplier.
        let mut rows: Vec<Eq> = Vec::new();
        for eq in eqs.iter() {
            // Every contact normal stays in the matrix, inside the 0.05 allowance with a zero target and no force
            // (NEXTGEN-MEASURE round 5: the 5-stack's sink to 8.8e-6 stud with the island's PCR).
            // A contact's friction rows stay in as bilateral rows with a zero target, so the support's friction holds the
            // contact point while the normal pushes out (FRICTION-O, fo-probe/dom-3 f17, a 0.3x3x1.2 tile striking the next:
            // Studio corrects 0.0047062 stud and 0.00076648 rad and leaves 1.19064e-3 of overlap; with these rows 0.0047062,
            // 0.00076649 and 1.19066e-3, without them 0.0036, 0.00035 and 0.92e-3). A frictionless contact keeps none.
            let friction = position_friction() && !eq.joint && matches!(eq.kind, Kind::Tangent | Kind::TangentSecond) && eq.friction > 0.0;
            if eq.shift == 0.0 && !eq.positional && (eq.joint || eq.kind != Kind::Normal) && !friction { continue; }
            let w = Self::inverse_mass(&weights, eq) + eq.boundary_pose;
            let mut row = *eq;
            row.magnitude_axes = 1;
            row.mu = 0.0;
            row.alpha = 0.0;
            // A slack row that left the velocity stage still pushes here.
            (row.exits, row.left) = (false, false);
            // In velocity units u = Δx/dt, as Roblox's PCR stop rule measures it.
            row.target = eq.shift / dt;
            row.k = if eq.joint {
                0.0
            } else {
                // 1/K = 1/ρ + c_pos·w with ρ = Penalty·F/240², F the force the velocity stage's start penalty carried:
                // max(m·g, λ_prev), or for a new contact max(m·g, μ_eff·approach/dt). The ball and face-down cube at
                // rest fit to 4 digits (spec §5.4, §12.5). On the step after an impact the contact still carries the
                // impact force, though its own λ is small or slack: Studio's shares 0.93429 (solver-probes/bounce
                // e0.5-h0.5 f6), 0.94129 (e0-h5 f15) and 0.93694 (measure-contact/rebound-grid e1_1_1 f5, no gravity),
                // against 0.93425, 0.94129 and 0.93692 from λ_prev, where this step's |λ| gave 0.836, 0.837 and the
                // 0.487 floor. On an impact step it is the approach force, not |λ|: a 3x2x3 box landing 0.18 to 0.48
                // deep on its four corners (sleep/rest residues 0, 2 and 3, Studio trace solve 1388) keeps 0.979597,
                // 0.979803 and 0.979700 of its position target, which the approach force gives to 0.06% and |λ| misses
                // by 22% (a corner's μ_eff is 3.49 for the box's 18, not 18/4).
                let force = eq.force.max(eq.mass * g);
                // Floored at the row's effective pose mass when gravity and the contact force vanish (NEXTGEN-MEASURE).
                let floor = if w > 0.0 { 1.0 / w } else { 1e-12 };
                let penalty = (PENALTY * force).min(PENALTY_MAX) / (FINE * FINE);
                1.0 / (1.0 / penalty.max(floor) + CONTACT_POSITION_COMPLIANCE * w)
            };
            row.rho = w;
            row.kind = if (eq.joint && eq.kind != Kind::Normal) || friction { Kind::Bounded } else { Kind::Normal };
            // A bounded row keeps which side it may push (CONSTRAINTS-A: a stop must not pull in the position stage).
            row.lo = if eq.joint && eq.lo >= 0.0 { 0.0 } else { f64::NEG_INFINITY };
            row.hi = if eq.joint && eq.hi <= 0.0 { 0.0 } else { f64::INFINITY };
            row.active = true;
            rows.push(row);
        }
        // Joint rows: PenaltyScaling·μ̄ of their block on the position stage's weights (NEXTGEN-MEASURE round 4: the
        // unit-cube share 0.99582 against 0.9958 measured).
        let mut k32 = vec![0.0f32; rows.len()];
        let mut pin32 = vec![[0.0f32; 3]; rows.len()];
        let mut e = 0;
        while e < rows.len() {
            let mut end = e + 1;
            if rows[e].joint {
                while end < rows.len() && rows[end].joint && rows[end].owner == rows[e].owner && rows[end].body == rows[e].body && rows[end].block == rows[e].block { end += 1; }
                let trace: f64 = rows[e..end].iter().map(|row| row.rho).sum();
                let block = if trace > 0.0 { (end - e) as f64 / trace } else { 0.0 };
                for row in &mut rows[e..end] { row.k = 1.0 / (1.0 / (row.position_scale * block).max(1e-12) + row.joint_compliance(block, 0.0)); }
                // The same K in float32 for Direct_TwoBody: f32(1/(f32(1/125) + f32(2e-7))) for two unit cubes; a rigid row has no compliance.
                let block32 = block as f32;
                for (row, k) in rows[e..end].iter().zip(&mut k32[e..end]) {
                    let compliance = if row.rigid { 0.0 } else { JOINT_COMPLIANCE as f32 / block32 };
                    *k = if block32 > 0.0 { 1.0 / (1.0 / (row.position_scale as f32 * block32).max(1e-12) + compliance) } else { 0.0 };
                }
                if block32 > 0.0 {
                    for (row, pin) in rows[e..end].iter().zip(&mut pin32[e..end]) {
                        *pin = pin_penalty(row.position_scale as f32, block32, row.rigid, dt);
                    }
                }
            }
            e = end;
        }
        // The penalty's curvature, K·C·∇²C (NEXTGEN-MEASURE, FUZZ 1038; CONSTRAINTS-B-O rod probes): Studio lumps it onto
        // the diagonal, each solved coordinate taking the length of its row of the exact matrix over the solved coordinates
        // (`lumped_curvature`). A point block with arms (a pin, a rigid AlignPosition) curves through its ends' rotations;
        // a distance row with a span (a rod) through its direction as well.
        let mut extra: Vec<(usize, [f64; 6])> = Vec::new();
        let mut e = 0;
        while e < rows.len() {
            let mut end = e + 1;
            let free = rows[e].local.map(|l| l != FIXED);
            if rows[e].rail {
                while end < rows.len() && rows[end].rail && rows[end].arm == rows[e].arm && rows[end].owner == rows[e].owner
                    && rows[end].block == rows[e].block { end += 1; }
                if let Some(arms) = rows[e].arm && rail_curvature_on() {
                    let curvature = rail_curvature(&rows[e..end], arms, free, dt);
                    for side in 0..2 {
                        if free[side] { extra.push((rows[e].local[side] as usize, lumped_curvature(&curvature, free, side))); }
                    }
                }
            } else if let (Some(arms), Some(span)) = (rows[e].arm, rows[e].span) {
                let curvature = distance_curvature(span, arms, (rows[e].target * dt).abs() * rows[e].k);
                for side in 0..2 {
                    if free[side] { extra.push((rows[e].local[side] as usize, lumped_curvature(&curvature, free, side))); }
                }
            } else if let Some(arms) = rows[e].arm {
                while end < rows.len() && rows[end].arm == rows[e].arm && rows[end].span.is_none() && rows[end].owner == rows[e].owner
                    && rows[end].block == rows[e].block { end += 1; }
                let mut curvature = [[0.0; 12]; 12];
                for side in 0..2 {
                    if !free[side] { continue; }
                    let mut u = [0.0; 3];
                    // The whole correction's force acts at each end's own arm (equal and opposite through J's sign), as the
                    // exact Hessian of ½K|C|² gives; it isn't shared between the ends.
                    for row in &rows[e..end] {
                        for (wanted, j) in u.iter_mut().zip(&row.j[side][..3]) { *wanted += j * row.target; }
                    }
                    let block = point_curvature(u, arms[side], rows[e].k, dt);
                    for r in 0..3 { for c in 0..3 { curvature[6 * side + 3 + r][6 * side + 3 + c] = block[3 * r + c]; } }
                }
                for side in 0..2 {
                    if free[side] { extra.push((rows[e].local[side] as usize, lumped_curvature(&curvature, free, side))); }
                }
            }
            e = end;
        }
        // Exact arithmetic is unchanged: the same solution as the f64 solve of u = Δx/dt, scaled; only the rounding moves.
        // A curved island (`extra` non-empty) takes the f64 solve; every other two-body joint island keeps Direct_TwoBody,
        // in its pin form when a NextGen pin's point rows are in it.
        // The float32 stage applies a row to its one solved side and leaves out a support's pose term (`boundary_pose`):
        // any row against another body or an unprepared support keeps the float64 stage.
        // INTERIM: a step with a new contact (no carried force) keeps the float64 stage too. Studio's position stage takes
        // a new contact's impact force in its own float32 order, μ·((t − Jṽ)·rate) (or (μ·rate)·(t − Jṽ)), an ulp above
        // the velocity stage's (μ·(t − Jṽ))·rate on float-probes/first-landing-h5 residue 1 (traced: Studio's u and
        // residual need 5939.9560546875 for 5939.95556640625); with r-engine's inputs the float32 stage is exact on the
        // landings at h5 residue 0 and filters/groups-collide. Lifted when this stage forms that force itself (FLOAT-O).
        // Re-check set (land-check: moved a pose the float64 stage left on Studio's): bounce/materials-leather f23,
        // bounce/weights-floor-dominant f24, material-pairs/sample-bounce f18, seed/stack f7, measure-contact/recovery-clock
        // and client/recovery-clock f15.
        if let Some(pose32) = pose32 && extra.is_empty()
            && rows.iter().all(|row| !row.joint && row.local.contains(&FIXED) && row.boundary_pose == 0.0
                && (row.kind != Kind::Normal || row.lagged > 0.0)) {
            let correction = float32::position(&rows, pose32, g, dt);
            let shift = correction.iter().map(|c| std::array::from_fn(|i| f64::from(c[i]) * dt)).collect();
            return (shift, Some(correction));
        }
        let pin = pin_d2b() && rows.iter().any(|row| row.pin);
        if n == 2 && !rows.is_empty() && rows.iter().all(|row| row.joint) && extra.is_empty()
            && let Some(correction) = Self::direct_two_body(&weights, &rows, &k32, pin.then_some(&pin32[..]), ranked, dt) {
            let shift = correction.iter().map(|c| std::array::from_fn(|i| f64::from(c[i]) * dt)).collect();
            return (shift, Some(correction));
        }
        if n > 2 {
            blocks.structure(&rows);
            blocks.prepare(&weights, &rows, n);
        }
        let _ = Self::newton(&weights, &mut rows, &[], grad, delta, dense, diag, pcr, blocks, n, cap, &[], dt, &extra);
        ((0..n).map(|l| std::array::from_fn(|c| delta[6 * l + c] * dt)).collect(), None)
    }

    /// Roblox's Direct_TwoBody position solve for two bodies coupled by joint rows: `(W + Σ K·JᵀJ)·Δ = Σ K·J·shift`
    /// assembled and factored as an LDLᵀ in float32, attachment 0's body eliminated first. Bit for bit on
    /// measure-constraints/plane-offset-clock's free pair at all four creation residues (a −0.999998868, b −0.999998927
    /// after 4 passes; −0.999998808 and −0.999998987 after 3), where the f64 solve, Cholesky, Cramer's rule and
    /// eliminating b first all miss by an ULP or more (CONSTRAINTS-B-O). The right-hand side is in position units; with a
    /// row at its cap (a RodConstraint's 72·dt) it is in velocity units, u = shift/h, which gives rod-recovery's capped
    /// compression and stretch to the bit. Returns each body's correction velocity: x itself in velocity units, f32(Δ/h)
    /// in position units (the integrator adds f32(correction·h), which gives Δ back on the measured pair). None when no
    /// row couples the two bodies, which Roblox solves per body.
    ///
    /// A pin's island (`pin`, each row's [K, ρh, sc] from `pin_penalty`) takes Studio's other form, fitted on the worst
    /// body's exact u at the first solves of zz-probe/pin-gap-lanes and pin-fixed-arm and confirmed closed loop on
    /// fuzz/ball-socket-constraint-52, hinge-constraint-51 and universal-constraint-55's px (CONSTRAINTS-A-O). The body
    /// Studio numbers first (`ranked`, body::Rank) is eliminated first: on those rigs attachment 1's, the later made of two
    /// equal parts; on zz-probe/pin-order-size's 2x1x1-against-1.2-stud lanes the 2x1x1 part, whichever attachment it
    /// carries or was made first, to the bit (attachment 1's body first misses by 10 and 53 ulps). Each pivot is a
    /// reciprocal (l = a·(1/d), x·(1/d)), and every row is in velocity units
    /// with the right-hand side h·((ρh·t)·sc), t = shift/h. The plane and rod form above misses those lanes; this form
    /// misses plane-offset-clock by 27-41 ULP, because d2 = d − l·K cancels by about K/w.
    #[allow(clippy::needless_range_loop)]
    fn direct_two_body(weights: &Local, rows: &[Eq], k32: &[f32], pin: Option<&[[f32; 3]]>, ranked: usize, dt: f64) -> Option<Vec<[f32; 6]>> {
        // A joint row's side 0 is its attachment 0's body (Row::bodies), so the first coupling row names each attachment's body.
        let coupling = rows.iter().find(|row| row.local[0] != FIXED && row.local[1] != FIXED && row.local[0] != row.local[1])?;
        // A pin eliminates the body Studio numbers first in the island (`ranked`, its local index, body::Rank); the plane
        // form attachment 0's (`plane_by_rank`: the body numbered last).
        let first = match pin {
            Some(_) if two_body_order() => ranked,
            None if two_body_order() && plane_by_rank() => 1 - ranked,
            _ => coupling.local[usize::from(pin.is_some())] as usize,
        };
        let order = [first, 1 - first];
        let slot = |l: u32| if l as usize == first { 0 } else { 6 };
        let h = dt as f32;
        let velocity = pin.is_some() || rows.iter().any(|row| row.capped);
        let mut a = [[0.0f32; 12]; 12];
        let mut x = [0.0f32; 12];
        for (s, &l) in order.iter().enumerate() {
            for c in 0..3 { a[6 * s + c][6 * s + c] = weights.m[l] as f32; }
            let i = &weights.inertia[l];
            for r in 0..3 { for c in 0..3 { a[6 * s + 3 + r][6 * s + 3 + c] = i[c * 3 + r] as f32; } }
        }
        for (index, row) in rows.iter().enumerate() {
            let k = pin.map_or(k32[index], |chain| chain[index][0]);
            // The active set of the f64 path's evaluate at rest: a one-sided row keeps its penalty and pushes only when its
            // target does; a bounded row whose target leaves its bounds drops out.
            let y = row.k * row.target;
            let (kept, push) = if row.kind == Kind::Normal { (true, y > 0.0) } else { let on = y > row.lo && y < row.hi; (on, on) };
            if !kept { continue; }
            let shift = row.shift as f32;
            let p = match pin {
                _ if !push => 0.0,
                Some(chain) => h * ((chain[index][1] * (shift / h)) * chain[index][2]),
                None if velocity => k * (shift / h),
                None => k * shift,
            };
            for sa in 0..2 {
                if row.local[sa] == FIXED { continue; }
                let oa = slot(row.local[sa]);
                for r in 0..6 {
                    let ja = row.j[sa][r] as f32;
                    if ja == 0.0 { continue; }
                    x[oa + r] += ja * p;
                    let weight = ja * k;
                    for sb in 0..2 {
                        if row.local[sb] == FIXED { continue; }
                        let ob = slot(row.local[sb]);
                        for c in 0..6 {
                            let jb = row.j[sb][c] as f32;
                            if jb != 0.0 { a[oa + r][ob + c] += weight * jb; }
                        }
                    }
                }
            }
        }
        // LDLᵀ, right-looking: l = a_ik/d, then a_ij −= l·a_jk with a_jk not yet scaled (d2 = a22 − l·a12 on the pair).
        for k in 0..12 {
            let d = a[k][k];
            if !(d > 0.0 && d.is_finite()) { return None; }
            let mut l = [0.0f32; 12];
            let recip = 1.0 / d;
            for i in k + 1..12 { l[i] = if pin.is_some() { a[i][k] * recip } else { a[i][k] / d }; }
            for i in k + 1..12 {
                if l[i] == 0.0 { continue; }
                for j in k + 1..=i { a[i][j] -= l[i] * a[j][k]; }
            }
            for i in k + 1..12 { a[i][k] = l[i]; }
        }
        for i in 0..12 { for k in 0..i { if a[i][k] != 0.0 { x[i] -= a[i][k] * x[k]; } } }
        for i in 0..12 { if pin.is_some() { x[i] *= 1.0 / a[i][i]; } else { x[i] /= a[i][i]; } }
        for k in (0..12).rev() { for i in k + 1..12 { if a[i][k] != 0.0 { x[k] -= a[i][k] * x[i]; } } }
        let mut correction = vec![[0.0f32; 6]; 2];
        for (s, &l) in order.iter().enumerate() {
            correction[l] = std::array::from_fn(|c| if velocity { x[6 * s + c] } else { x[6 * s + c] / h });
        }
        Some(correction)
    }

}

/// The curvature of a penalised point displacement through its end's rotation: dt·k·[(u·a)I − ½(u aᵀ + a uᵀ)], row-major,
/// for a point at arm `a` asked to move with velocity `u` under penalty `k`.
fn point_curvature(u: [f64; 3], a: [f64; 3], k: f64, dt: f64) -> [f64; 9] {
    let along = u[0] * a[0] + u[1] * a[1] + u[2] * a[2];
    std::array::from_fn(|i| {
        let (r, c) = (i / 3, i % 3);
        dt * k * ((if r == c { along } else { 0.0 }) - 0.5 * (u[r] * a[c] + a[r] * u[c]))
    })
}

/// `scale`·∇²|p₁ − p₀| over both ends' (linear, angular) coordinates, p_b = x_b + θ_b × a_b, for a span `d` = p₁ − p₀:
/// the direction's turn (I − n nᵀ)/|d| through each point's motion, and each end's rotation curving its point along ±n.
fn distance_curvature(d: [f64; 3], arms: [[f64; 3]; 2], scale: f64) -> [[f64; 12]; 12] {
    let length = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    let mut h = [[0.0; 12]; 12];
    if length <= 0.0 || scale == 0.0 { return h; }
    let n = d.map(|x| x / length);
    let unit = |i: usize, j: usize| if i == j { 1.0 } else { 0.0 };
    // δp_b = δx_b − [a_b]× δθ_b: the point's response to each coordinate; ∂C/∂p_b = ±n.
    let point = |side: usize| -> [[f64; 6]; 3] {
        let a = arms[side];
        let skew = [[0.0, -a[2], a[1]], [a[2], 0.0, -a[0]], [-a[1], a[0], 0.0]];
        std::array::from_fn(|i| std::array::from_fn(|c| if c < 3 { unit(i, c) } else { -skew[i][c - 3] }))
    };
    let p = [point(0), point(1)];
    let sign = [-1.0, 1.0];
    for (s0, p0) in p.iter().enumerate() {
        for (s1, p1) in p.iter().enumerate() {
            for r in 0..6 { for c in 0..6 {
                let mut v = 0.0;
                for i in 0..3 { for j in 0..3 { v += p0[i][r] * (unit(i, j) - n[i] * n[j]) * p1[j][c]; } }
                h[6 * s0 + r][6 * s1 + c] = scale * sign[s0] * sign[s1] * v / length;
            } }
        }
    }
    for side in 0..2 {
        let (g, a) = (n.map(|x| sign[side] * x), arms[side]);
        let along = g[0] * a[0] + g[1] * a[1] + g[2] * a[2];
        for r in 0..3 { for c in 0..3 {
            h[6 * side + 3 + r][6 * side + 3 + c] += scale * (0.5 * (g[r] * a[c] + a[r] * g[c]) - along * unit(r, c));
        } }
    }
    h
}

/// The curvature of a rail block (a prismatic or cylindrical rail), Σ K·(dt·target)·∇²C over both ends' (linear,
/// angular) coordinates, for C = (R₀n)·(p₁ − p₀): the normal n turns with end 0 and the point p₁ is end 1's attachment,
/// at arms D (end 0) and r (end 1). End 0's own point cancels against its normal's turn, which leaves
/// θ₀θ₀ ½(n Dᵀ + D nᵀ) − (n·D)I, θ₀x₀ −[n]×, θ₀x₁ [n]×, θ₀θ₁ (n·r)I − r nᵀ and θ₁θ₁ ½(n rᵀ + r nᵀ) − (n·r)I.
/// Lumped (`lumped_curvature`), it fits Studio's traced first solves of a body born off its rail (S31 movers):
/// fuzz-reduce-c1/r1350-nocontact (a 71.6-mass cylinder 4.5 studs off a prismatic) moves 0.271896 stud and 0.0494115 rad
/// for Studio's 0.271896 and 0.049412 (0.346823 and 0.052062 without it), with Studio's position-stage energy 12380.04,
/// and r1337-nocontact (a 0.017-mass wedge) 0.250389 and 0.0478925 for 0.250388575 and 0.0478924832.
/// A PlaneConstraint's row (uncapped) takes none: r1250-nocontact's 2.6-stud first step matches Studio to 5e-6 without it
/// and misses by a stud with it.
fn rail_curvature(rows: &[Eq], arms: [[f64; 3]; 2], free: [bool; 2], dt: f64) -> [[f64; 12]; 12] {
    let mut h = [[0.0; 12]; 12];
    let unit = |i: usize, j: usize| if i == j { 1.0 } else { 0.0 };
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let (d, r) = (arms[0], arms[1]);
    for row in rows {
        let scale = row.k * row.target * dt;
        if scale == 0.0 { continue; }
        // End 0's linear Jacobian is the normal (`Row::point`: −axis on end 0, +axis on end 1).
        let n: [f64; 3] = if free[0] { [row.j[0][0], row.j[0][1], row.j[0][2]] } else { [-row.j[1][0], -row.j[1][1], -row.j[1][2]] };
        let skew = [[0.0, -n[2], n[1]], [n[2], 0.0, -n[0]], [-n[1], n[0], 0.0]];
        let (nd, nr) = (dot(n, d), dot(n, r));
        for i in 0..3 { for j in 0..3 {
            h[3 + i][3 + j] += scale * (0.5 * (n[i] * d[j] + d[i] * n[j]) - nd * unit(i, j));
            h[3 + i][j] -= scale * skew[i][j];
            h[j][3 + i] -= scale * skew[i][j];
            h[3 + i][6 + j] += scale * skew[i][j];
            h[6 + j][3 + i] += scale * skew[i][j];
            h[3 + i][9 + j] += scale * (nr * unit(i, j) - r[i] * n[j]);
            h[9 + j][3 + i] += scale * (nr * unit(i, j) - r[i] * n[j]);
            h[9 + i][9 + j] += scale * (0.5 * (n[i] * r[j] + r[i] * n[j]) - nr * unit(i, j));
        } }
    }
    h
}

/// Studio's lumped curvature (CONSTRAINTS-B-O rod probes): end `side`'s six diagonal entries, each the length of its row of
/// `h` over the solved ends' coordinates. A rod's one solve then tilts towards its larger world components (0 on an axis
/// and on the diagonals, 10.7° at 22.5°) and stops short on a diagonal: fifteen traced first solves of a ball on a rod,
/// every direction and error 0.05–0.3, to 1e-7; two balls on a rod to 4 digits; an attachment 0.3 off the centre, turned
/// or not, to 1e-6 in both the move and the turn. Never negative: a rod born short curves its solve as one born long
/// (corr 0.294598 traced and replayed, 0.318744 with a signed term).
fn lumped_curvature(h: &[[f64; 12]; 12], free: [bool; 2], side: usize) -> [f64; 6] {
    std::array::from_fn(|r| {
        let row = &h[6 * side + r];
        (0..12).filter(|&c| free[c / 6]).map(|c| row[c] * row[c]).sum::<f64>().sqrt()
    })
}

//! The solver trace: with `R_ENGINE_PHYSICS_SOLVER_TRACE=<file>`, every island step appends one JSON line with the quantities
//! Roblox's own trace logs (`DFFlagDebugSimPrimalConvergenceLogging` / `ObjectiveLogging`): dt, bodies, rows, budgets, the
//! linear solver and its iterations, the KKT residuals and the objective terms per dual iteration, and the step's end.
//! With `R_ENGINE_PHYSICS_SOLVER_TRACE_ROWS=<n>` the first n island steps also list every row (owner, block, bodies, axis
//! kind), its signed residual `Jv − target + αμ` and multiplier after each dual iteration, and its position-stage input
//! shift beside the moved `J·dx`. It changes no result.
use super::{Eq, Kind, Local, NextGen, FIXED};
use super::super::constraints::{AXIAL_FRICTION_BLOCK, idle_limits_on};
use super::super::rows::Logged;
use std::io::Write as _;

#[derive(Clone, Copy)]
pub(super) enum Solver { BlockDiagonal, TwoBody, Pcr, PcrSimd }

impl Solver {
    fn name(self) -> &'static str {
        match self {
            Self::BlockDiagonal => "Direct_BlockDiagonal",
            Self::TwoBody => "Direct_TwoBody",
            Self::Pcr => "Iterative_PCR",
            Self::PcrSimd => "Iterative_PCR_SIMD",
        }
    }
}

pub(super) struct Trace {
    out: std::io::BufWriter<std::fs::File>,
    rows_left: u64,
    rows_from: u64,
}

impl Trace {
    pub fn from_environment() -> Option<Self> {
        let path = crate::env_track::var_os(crate::env_track::Key::R_ENGINE_PHYSICS_SOLVER_TRACE)?;
        let file = std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?;
        let number = |key| crate::env_track::var(key).and_then(|n| n.trim().parse().ok()).unwrap_or(0);
        Some(Self { out: std::io::BufWriter::new(file), rows_left: number(crate::env_track::Key::R_ENGINE_PHYSICS_SOLVER_TRACE_ROWS),
            rows_from: number(crate::env_track::Key::R_ENGINE_PHYSICS_SOLVER_TRACE_ROWS_FROM) })
    }

    /// Whether this island step lists its rows: the first `R_ENGINE_PHYSICS_SOLVER_TRACE_ROWS` steps from frame
    /// `R_ENGINE_PHYSICS_SOLVER_TRACE_ROWS_FROM` (default 0) on.
    pub fn take_rows(&mut self, frame: u64) -> bool {
        if self.rows_left == 0 || frame < self.rows_from { return false; }
        self.rows_left -= 1;
        true
    }

    pub fn write(&mut self, mut step: serde_json::Value, solve: u64) {
        step["solve"] = solve.into();
        let _ = writeln!(self.out, "{step}");
    }

    pub fn flush(&mut self) { let _ = self.out.flush(); }
}

pub(super) struct Step {
    value: serde_json::Value,
    its: Vec<serde_json::Value>,
    rows: bool,
}

fn json(x: f64) -> serde_json::Value {
    serde_json::Number::from_f64(x).map_or(serde_json::Value::Null, serde_json::Value::Number)
}

/// A number for the replay input: finite ones as JSON numbers, the rest as "Infinity", "-Infinity" or "NaN" (JavaScript's
/// `Number()` reads all three back).
pub(super) fn exact(x: f64) -> serde_json::Value {
    serde_json::Number::from_f64(x).map_or_else(|| serde_json::Value::String(if x.is_nan() { "NaN".into() } else if x > 0.0 { "Infinity".into() } else { "-Infinity".into() }),
        serde_json::Value::Number)
}

/// Studio's count of a solve's constraints and rows (linear, angular, unilateral), and the constraint each row counts
/// under (None: Studio logs no row for it).
/// - A contact point is one constraint (its Normal row), and so is each joint row block: a hinge's point and bend blocks
///   are two (s41 hundred-link chain: 200 constraints for 100 hinges).
/// - A hinge's axial friction row counts under the alignment rows it follows, its first solve included, where its zero
///   bound makes it Prescribed: a free hinge is 2 constraints with 3 angular rows (rope-light-carrier-hinged;
///   chain-start-collidable 200 and 300).
/// - Other Prescribed rows (Torque, RocketPropulsion) are forces to Studio, which logs no row for them.
/// - Unilateral counts contact normals and a joint's one-sided rows with a finite bound: a winch's row counts
///   (measure-constraints/loaded-winch: 3 for 3 winches), a taut rope or an engaged limit is a linear row with
///   unilateral 0 (nextgen-mech-fix/cradle-tangent-start, nextgen-triage/servo-limit-start-slack). An engaged rod cone
///   or angular limit counts unilateral (measure-constraints/rod-cones: 0 to 5 for five rods, as many as r-engine engages;
///   solver-probes/joint-rows: 0 to 2 for two limited hinges; torsion-stop-angle: one per arm on its stop).
/// - A limit Studio keeps while inactive (`Logged::Idle`, a fixed zero impulse in r-engine) is a row of its limit's
///   constraint: a limited rod is 2 constraints with 3 linear rows on every solve (rod-cones: 10 and 15 for five rods),
///   a limited spring 2 with 2 (constraint-props/spring-stop-inactive, spring-stop-outside), a limited hinge's pair of
///   limits 1 constraint with 1 angular row (joint-rows).
/// - A torsion spring's row, kept at zero gains, and an angular servo's row count linear (`Logged::Linear`); so does a
///   SpringConstraint's row kept at zero gains, one constraint of its own (measure-contact/hinge-pairs2).
/// - A legacy velocity mover's axis with no capacity (`Logged::ZeroAxis`, a fixed zero impulse in r-engine) is a row of its
///   mover's own block: a BodyVelocity with MaxForce (cap, 0, 0) is 1 constraint with 3 linear rows
///   (movers/velocity-first-steps: 25 linear and 15 angular rows).
fn unilateral(eq: &Eq) -> bool {
    eq.kind == Kind::Normal && (!eq.joint || eq.hi.is_finite() || matches!(eq.logged, Logged::RodCone | Logged::AngularLimit))
}

/// Whether Studio counts the row as angular: by its axis, but a torsion spring's or an angular servo's row is linear.
fn counted_angular(eq: &Eq) -> bool {
    eq.angular && eq.logged != Logged::Linear
}

fn studio_counts(eqs: &[Eq]) -> (Vec<Option<usize>>, [usize; 3], usize) {
    let mut of = Vec::with_capacity(eqs.len());
    let mut rows = [0usize; 3];
    let mut constraints = 0usize;
    let mut group = None;
    for eq in eqs {
        let friction = eq.joint && eq.block == AXIAL_FRICTION_BLOCK && group.is_some_and(|(owner, _)| owner == eq.owner);
        if eq.kind == Kind::Prescribed && !friction && !(eq.joint && eq.logged != Logged::AsSolved) {
            of.push(None);
            group = None;
            continue;
        }
        if counted_angular(eq) { rows[1] += 1 } else { rows[0] += 1 }
        if unilateral(eq) { rows[2] += 1; }
        if eq.joint {
            // A limit's rows (a rod's two cones, a spring's stop, a hinge's lower and upper limit) are one constraint to
            // Studio, engaged or not; r-engine gives them their own blocks for the block penalty. A cylinder's linear and
            // angular limits stay two (R_ENGINE_IDLE_LIMIT_ROWS=0: one, as before).
            let key = (eq.owner, match eq.logged {
                Logged::AsSolved | Logged::Linear | Logged::ZeroAxis => eq.block,
                Logged::Idle | Logged::RodCone | Logged::AngularLimit => u16::MAX - u16::from(eq.angular && idle_limits_on()),
            });
            if group != Some(key) && !friction { constraints += 1; }
            group = Some(key);
        } else {
            group = None;
            if eq.kind == Kind::Normal { constraints += 1; }
        }
        of.push(Some(constraints.saturating_sub(1)));
    }
    (of, rows, constraints)
}

impl Step {
    #[allow(clippy::too_many_arguments)]
    pub fn new(frame: u64, phase: u8, island: usize, dt: f64, bodies: usize, eqs: &[Eq], masses: &[f64], al: usize, linear: usize,
        rows_listed: bool) -> Self {
        let (of, rows, constraints) = studio_counts(eqs);
        let total: f64 = masses.iter().sum();
        let mut value = serde_json::json!({
            "solver": "nextgen", "phase": phase, "f": frame, "island": island, "dt": dt, "bodies": bodies, "constraints": constraints,
            "rows": { "linear": rows[0], "angular": rows[1], "unilateral": rows[2] },
            "mass": { "total": total, "min": masses.iter().copied().fold(f64::INFINITY, f64::min), "max": masses.iter().copied().fold(0.0, f64::max) },
            "stages": { "velocity": { "budgets": { "al": al, "newton": 1, "linear": linear } } },
        });
        if rows_listed {
            value["rowList"] = eqs.iter().enumerate().map(|(index, eq)| {
                let bodies = eq.body.map(|b| if b == FIXED { serde_json::Value::Null } else { b.into() });
                serde_json::json!({
                "row": index, "constraint": of[index],
                "owner": eq.owner.map(|id| format!("{}:{}", id.index, id.generation)),
                "block": eq.block, "joint": eq.joint, "angular": eq.angular, "countedAngular": counted_angular(eq),
                "unilateral": unilateral(eq),
                "kind": format!("{:?}", eq.kind),
                "bodies": bodies,
                "rho": json(eq.rho), "alpha": json(eq.alpha), "k": json(eq.k), "target": json(eq.target),
                "shift": json(eq.shift), "lo": json(eq.lo), "hi": json(eq.hi),
                })
            }).collect();
        }
        Self { value, its: Vec::with_capacity(al), rows: rows_listed }
    }

    /// When this step lists its rows: everything its velocity stage starts from, for tools/physics/replay.mjs to repeat it
    /// offline. Each body's masses and velocities (v the first iterate, v0 before gravity, vt the target), each row as
    /// the solve sees it after its penalties and pivot linearization, the pivots and distance rows that relinearize every
    /// iterate, and the switches the stage reads. A float32 block-diagonal solve (`float32`) is not repeated by the
    /// replay, so it records only that. Numbers are exact (shortest round trip); ±∞ and NaN are strings.
    pub fn replay(&mut self, local: &Local, eqs: &[Eq], pivots: &[super::point::Pivot], distances: &[super::distance::ActiveDistance],
        float32: bool) {
        if !self.rows { return; }
        if float32 { self.value["replay"] = serde_json::json!({ "float32": true }); return; }
        let six = |v: &[f64]| v.iter().map(|&x| exact(x)).collect::<Vec<_>>();
        let local_index = |l: u32| if l == FIXED { serde_json::Value::Null } else { l.into() };
        self.value["replay"] = serde_json::json!({
            "float32": false,
            "switches": { "distanceProjector": super::distance::projector_rows(), "forceFlat": !super::force_flat_off(),
                "dualAfterCut": super::point::dual_after_cut(), "slackExitIterate": super::SLACK_EXIT_ITERATE,
                "penaltyMax": super::PENALTY_MAX, "linearRelative": super::LINEAR_RELATIVE, "linearAbsolute": super::LINEAR_ABSOLUTE },
            "bodies": (0..local.id.len()).map(|l| serde_json::json!({
                "m": exact(local.m[l]), "invM": exact(local.inv_m[l]), "inertia": six(&local.inertia[l]),
                "invInertia": six(&local.inv_inertia[l]), "v": six(&local.v[l]), "v0": six(&local.v0[l]), "vt": six(&local.vt[l]),
            })).collect::<Vec<_>>(),
            "rows": eqs.iter().map(|eq| serde_json::json!({
                "kind": format!("{:?}", eq.kind), "local": eq.local.map(local_index), "j": eq.j.map(|j| six(&j)),
                "target": exact(eq.target), "lo": exact(eq.lo), "hi": exact(eq.hi), "alpha": exact(eq.alpha), "rho": exact(eq.rho),
                "k": exact(eq.k), "mu": exact(eq.mu), "friction": exact(eq.friction), "joint": eq.joint, "exits": eq.exits,
                "left": eq.left, "axes": eq.magnitude_axes, "curved": eq.curved, "mass": exact(eq.mass), "force": exact(eq.force),
                "lagged": exact(eq.lagged), "boundary": exact(eq.boundary), "sign": exact(eq.sign), "active": eq.active,
                "angular": eq.angular, "rigid": eq.rigid, "scale": exact(eq.scale), "p": exact(eq.p), "h": eq.h.map(exact),
                "body": eq.body.map(local_index), "owner": eq.owner.map(|o| format!("{o:?}")), "block": eq.block,
                "distance": matches!(eq.write, super::Write::Distance { .. }), "logged": format!("{:?}", eq.logged),
            })).collect::<Vec<_>>(),
            "pivots": pivots.iter().map(|p| p.dump()).collect::<Vec<_>>(),
            "distances": distances.iter().map(|d| d.dump()).collect::<Vec<_>>(),
        });
    }

    /// After a dual iteration: every row's signed residual and multiplier, when this step lists its rows.
    pub fn row_state(&mut self, local: &Local, eqs: &[Eq]) {
        if !self.rows { return; }
        let Some(last) = self.its.last_mut() else { return };
        last["rows"] = serde_json::json!({
            "residual": eqs.iter().map(|eq| json(NextGen::jv(local, eq, &local.v) - eq.target + eq.alpha * eq.mu)).collect::<Vec<_>>(),
            "mu": eqs.iter().map(|eq| json(eq.mu)).collect::<Vec<_>>(),
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn iteration(&mut self, al: usize, (stationarity, feasibility): (f64, f64), (iterations, residual, gradient): (usize, f64, f64),
        solver: Solver, before: (f64, f64), after: (f64, f64), error: f64) {
        self.its.push(serde_json::json!({
            "al": al, "kkt": [json(stationarity), json(feasibility)],
            "newton": { "res": json(gradient), "linear_solver": solver.name(), "iterations": iterations, "residual": json(residual) },
            "obj": { "inertial_term_before": json(before.0), "inertial_term_after": json(after.0),
                "constraint_al_before": json(before.1), "constraint_al_after": json(after.1) },
            "error": json(error),
        }));
    }

    pub fn position(&mut self, local: &Local, eqs: &[Eq], shift: &[[f64; 6]], dt: f64) {
        let scale = 1.0 / (dt * dt);
        // ½·Δuᵀ·W·Δu on the position stage's own weights: m^0.3 for the move, 20·I·m^0.3/m for the turn. Studio counts the
        // turn too: fuzz-reduce-c1/r1314-nocontact's rope corrects by rotation alone, and Studio logs 3612.8663 where the
        // turn gives 3612.8672 and the move 0. The turn weight is confirmed only on isotropic inertia (that TrussPart cube,
        // and the 2x1x2 blocks of measure-contact/rope-drag-*); fuzz-reduce-c1/r1387-nomover's CornerWedge still differs at
        // its first position stage, an open lead.
        let mut inertial = 0.0;
        for (l, dx) in shift.iter().enumerate() {
            let m = local.m[l];
            let a = m.powf(super::POSITION_EXPONENT);
            let i = &local.inertia[l];
            let turn: f64 = (0..3).map(|r| (0..3).map(|c| dx[3 + r] * i[3 * r + c] * dx[3 + c]).sum::<f64>()).sum();
            inertial += 0.5 * a * (dx[0] * dx[0] + dx[1] * dx[1] + dx[2] * dx[2]) + 0.5 * a * super::POSITION_ANGULAR / m * turn;
        }
        let mut before = 0.0;
        let mut after = 0.0f64;
        for eq in eqs.iter().filter(|eq| eq.shift != 0.0) {
            before += 0.5 * eq.shift * eq.shift;
            let mut moved = 0.0;
            for side in 0..2 {
                if eq.local[side] == FIXED { continue; }
                let l = eq.local[side] as usize;
                for c in 0..6 { moved += eq.j[side][c] * shift[l][c]; }
            }
            after = after.max((eq.shift - moved).abs());
        }
        self.value["stages"]["position"] = serde_json::json!({
            "budgets": { "al": 1, "newton": 1 },
            "inertial_term_after": json(inertial * scale), "shift_squared_half": json(before * scale), "max_error_after": json(after),
        });
        if self.rows {
            // Per row: the input shift (stud) and the J·dx the position step moved it by.
            let moved: Vec<_> = eqs.iter().map(|eq| {
                let mut moved = 0.0;
                for side in 0..2 {
                    if eq.local[side] == FIXED { continue; }
                    let l = eq.local[side] as usize;
                    for c in 0..6 { moved += eq.j[side][c] * shift[l][c]; }
                }
                json(moved)
            }).collect();
            self.value["stages"]["position"]["rows"] = serde_json::json!({
                "shift": eqs.iter().map(|eq| json(eq.shift)).collect::<Vec<_>>(), "moved": moved,
            });
        }
    }

    pub fn finish(mut self, local: &Local, shift: &[[f64; 6]], dt: f64) -> serde_json::Value {
        let mut speed = 0.0f64;
        let mut correction = 0.0f64;
        let mut displacement = 0.0f64;
        for (l, v) in local.v.iter().enumerate() {
            let s = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            speed = speed.max(s);
            let dx = shift.get(l).copied().unwrap_or([0.0; 6]);
            let c = (dx[0] * dx[0] + dx[1] * dx[1] + dx[2] * dx[2]).sqrt();
            correction = correction.max(c);
            let d = [v[0] * dt + dx[0], v[1] * dt + dx[1], v[2] * dt + dx[2]];
            displacement = displacement.max((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt());
        }
        self.value["stages"]["velocity"]["its"] = serde_json::Value::Array(self.its);
        self.value["end"] = serde_json::json!({ "maxSpeed": json(speed), "maxCorr": json(correction), "maxDisp": json(displacement) });
        // A row-listed step also logs each body's velocity-stage result, the replay's end check.
        if self.rows { self.value["end"]["v"] = local.v.iter().map(|v| v.map(exact)).collect::<Vec<_>>().into(); }
        self.value
    }
}

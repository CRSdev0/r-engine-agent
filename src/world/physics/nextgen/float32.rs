//! A contact island's solved bodies stepped in Studio's float32 order (FLOAT-O), each body alone (an island with no
//! body-body row is Studio's Direct_BlockDiagonal: one 6×6 block per body). Fitted on Studio 0.749's own
//! iterate logs of resting boxes: 2×2×2 at 5.6 and 8, 3×2×3 at 12.6, 0.2³, and 3×1×2 landing in nine materials. Each
//! value below is one float32 rounding, in this order.
//!
//! - λ is a row's force (not its impulse), the inertial target ṽ is the body's velocity after gravity, and the step starts
//!   from the velocity before it.
//! - Per row, fixed for the step: `w = 1/m + Σ (Rᵀ(r×n))ᵢ²/Iᵢ` over the principal axes, `μ = 1/w`,
//!   `α = (1.001e-3·h²)/μ`, `P = clamp(750·F, 1000, 1e9)·(1/240²)` with `F = max(m·g, λ_prev)`, `ρ = P/h²`,
//!   `ρh = P·rate`, `sc = 1/(1 + ρ·α)`, `k = (ρ·sc)·h²`, with rate = 240/stride. A new contact (no carried force) instead
//!   takes `F = max(m·g, (μ·(t − Jṽ))·rate)`, t its bounce target, and `ρ = P·rate²` (`new_contact_order`).
//! - Per iteration: `p = max((λ − ρh·Jv)·sc, 0)`; gradient `m·(v − ṽ)` minus `J·(h·p)` row by row; Hessian `Σ k·JᵀJ`
//!   over the rows, then the mass added; an LDLᵀ solve (a decoupled axis moves by `−grad/H`, one rounding); then the
//!   same `p` from the new velocity as the row's next λ.
//!
//! The 1-ulp dead band of this gradient is why Studio's resting creep alternates −17689/−17690·2^-22 after an impact while
//! a float64 solve always lands on −17689 (c323a replays output-exact from the first contact step; dc1 1296/1296 dual
//! updates). Tangent rows take a ρ sized by their own carried force, floored at the weight (FRICTION-O) with their own
//! compliance, and a disc of radius μ·p_n checked for sticking first (FRICTION-O rules 5-7); their float32 order is not
//! fitted yet.
use glam::{Mat3, Vec3};
use super::{Eq, Kind, CONTACT_COMPLIANCE, CONTACT_POSITION_COMPLIANCE, DUAL_ITERATIONS, FINE, FIXED, PENALTY, PENALTY_FLOOR, PENALTY_MAX,
    POSITION_ANGULAR, POSITION_EXPONENT};

/// Which islands take the float32 order: `R_ENGINE_NG_FLOAT32=0` none (kill switch), `=single` one-body islands only (the
/// first form), otherwise every island with no body-body row whose bodies all qualify.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope { Off, Single, Islands }

pub(super) fn scope() -> Scope {
    static SCOPE: std::sync::OnceLock<Scope> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_NG_FLOAT32, &SCOPE, |v| match v {
        Some("0" | "off") => Scope::Off,
        Some("single") => Scope::Single,
        _ => Scope::Islands,
    })
}

/// Splits an island's rows by the one solved body each touches (`rows[l]`, in island order). False when a row touches
/// two solved bodies or none.
pub(super) fn split(eqs: &[Eq], n: usize, rows: &mut Vec<Vec<usize>>) -> bool {
    rows.iter_mut().for_each(Vec::clear);
    rows.resize_with(n, Vec::new);
    for (e, eq) in eqs.iter().enumerate() {
        let l = match eq.local { [FIXED, l] | [l, FIXED] if l != FIXED => l as usize, _ => return false };
        rows[l].push(e);
    }
    true
}

/// The fitted scope for one solved body's rows: contact rows only, each normal followed by its tangent pair; no sleeping
/// support; a diagonal body-frame inertia.
pub(super) fn qualifies(eqs: &[Eq], rows: &[usize], local_inertia: Mat3) -> bool {
    if rows.is_empty() || !rows.len().is_multiple_of(3) || local_inertia != Mat3::from_diagonal(principal(local_inertia)) { return false; }
    rows.as_chunks::<3>().0.iter().all(|&[normal, tangent, second]| eqs[normal].kind == Kind::Normal
        && eqs[tangent].kind == Kind::Tangent && eqs[second].kind == Kind::TangentSecond
        && [normal, tangent, second].iter().all(|&e| !eqs[e].joint && eqs[e].boundary == 0.0))
}

/// A body-frame inertia's principal moments (its diagonal).
pub(super) fn principal(inertia: Mat3) -> Vec3 { Vec3::new(inertia.x_axis.x, inertia.y_axis.y, inertia.z_axis.z) }

pub(super) struct Body32 {
    /// The solver's mass: the reciprocal of the stored inverse mass, as Studio solves (and logs) it. It is an ulp off
    /// the part's mass for some parts (Concrete 3x1x2: 14.418002 for 14.418001; Metal: 47.099995 for 47.099998).
    pub m: f32,
    pub inv_m: f32,
    /// World inertia, for the angular gradient and Hessian.
    pub inertia: Mat3,
    pub principal: Vec3,
    pub rot: Mat3,
    pub vt: [f32; 6],
    pub v0: [f32; 6],
    /// Gravity's magnitude, for a new contact's weight floor m·g.
    pub g: f32,
    /// FRICTION-O's cold-contact law is on (not `R_ENGINE_COLD_CONTACT=0`): a new contact's tangents take the weight's penalty.
    pub cold: bool,
    /// FRICTION-O's warm tangent penalty is on (not `R_ENGINE_WARM_TANGENT_RHO=0`): a warm contact's tangents take a penalty
    /// sized by the friction force they carried, floored at the weight.
    pub warm: bool,
    /// FRICTION-O's cold tangent cap is on (not `R_ENGINE_COLD_TANGENT_CAP=0`): a new contact's weight penalty is capped at
    /// PenaltyMax.
    pub cold_cap: bool,
}

#[derive(Clone, Copy, Default)]
struct Row32 { j: [f32; 6], target: f32, lam: f32, rho: f32, rho_h: f32, sc: f32, k: f32, friction: f32, p: f32, weight: f32 }

#[inline]
fn dot(j: &[f32; 6], v: &[f32; 6]) -> f32 {
    let mut s = 0.0f32;
    for c in 0..6 { s += j[c] * v[c]; }
    s
}

impl Row32 {
    /// `(λ − ρh·(Jv − target))·sc`, before projection.
    #[inline]
    fn trial(&self, v: &[f32; 6]) -> f32 {
        let jv = dot(&self.j, v);
        let c = if self.target != 0.0 { jv - self.target } else { jv };
        (self.lam - self.rho_h * c) * self.sc
    }
}

/// Whether a new contact's normal row takes Studio's impact order (kill switch `R_ENGINE_NG_NEW_CONTACT_ORDER=0` restores the
/// carried order for it). Studio forms the bounce t = f32(e·|v_n|) once, as the row's target, with
/// F = (μ·(t − Jṽ))·rate from ṽ after gravity, and ρ = P·rate² rather than P/h²: the bounce/custom-elastic and
/// weights-body-dominant impact logs' first iterate is bit-exact with both. A carried contact keeps ρ = P/h²: with
/// ρ = P·rate² on every contact, sleep/rest and sleep/wake-* (a resting box at 60 Hz) leave Studio on one frame (f19 vy
/// 2.4e-7 off) and their 1-ulp runs fall from 353/216/210 frames to 19; on new contacts only they keep them. Stride does
/// not decide it: ρ = P·rate² at 240 Hz only changes none of the 40 scenes. NextGen board (40 moved scenes, 468 lanes,
/// against the carried order everywhere): exact +17 lanes (+482 frames) / −4 (−71); known losses weights-equal g3 73 → 23
/// (its world-phase-3 impact, f23 vy 7.7e-6) and late-entry-bell g2 60 → 41.
fn new_contact_order() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_NG_NEW_CONTACT_ORDER, &ON, |v| !matches!(v, Some("0" | "off")))
}

/// A contact tangent's (ρ, ρh) under FRICTION-O's tangent penalty (`share_tangent_penalties`), for a normal of
/// reference mass `mass` that carried the friction force `carried` last step (None: a new contact). P =
/// min(Penalty·max(m·g, |F_t|), PenaltyMax)·f32(1/240²); a new contact's is Penalty·m·g, capped when `cold_cap`
/// (R_ENGINE_COLD_TANGENT_CAP), in the cold law's own rounding. Floored at the row's effective mass `mu`; `h` is the step
/// and `rate` the exact step rate 240/stride, as in `solve`.
fn tangent_rho(mass: f64, g: f32, carried: Option<f32>, cold_cap: bool, mu: f32, h: f32, rate: f32) -> (f32, f32) {
    let p = match carried {
        None => {
            let weight = PENALTY as f32 * (mass * f64::from(g)) as f32;
            (if cold_cap { weight.min(PENALTY_MAX as f32) } else { weight }) * (1.0 / (FINE * FINE) as f32)
        }
        Some(carried) => {
            let force = ((mass * f64::from(g)) as f32).max(carried);
            (PENALTY as f32 * force).min(PENALTY_MAX as f32) * (1.0 / (FINE * FINE) as f32)
        }
    };
    let h2 = h * h;
    let floor = mu / h2;
    if p / h2 >= floor { (p / h2, p * rate) } else { (floor, floor * h) }
}

/// One body's velocity-stage solve over its rows `body_rows` (normal, then the two tangents, per contact point). Returns
/// the final velocity (before write-back) and leaves each row's force in `forces[e]`, with `eqs[e].mu` set to the
/// matching impulse for later stages.
/// One recorded state of a float32 solve, for the solver trace: the body's velocity and its rows' forces (in `body_rows`
/// order), at the start and after each dual iteration.
pub(super) type Iterate = ([f32; 6], Vec<f32>);

pub(super) fn solve(eqs: &mut [Eq], body_rows: &[usize], body: &Body32, stride: usize, forces: &mut [f32],
    mut record: Option<&mut Vec<Iterate>>) -> [f32; 6] {
    let h = stride as f32 / 240.0;
    let h2 = h * h;
    let rate = FINE as f32 / stride as f32;
    let dt = f64::from(h);
    let mut rows: Vec<Row32> = Vec::with_capacity(body_rows.len());
    for (k, &e) in body_rows.iter().enumerate() {
        let eq = &eqs[e];
        let side = usize::from(eq.local[0] == FIXED);
        let j: [f32; 6] = std::array::from_fn(|c| eq.j[side][c] as f32);
        // The warm force: the normal's cached force as stored, a tangent's from its impulse.
        let lam = if eq.kind == Kind::Normal { eq.lagged as f32 } else { (eq.mu / dt) as f32 };
        let mut row = Row32 { j, target: eq.target as f32, lam, friction: eq.friction as f32, ..Row32::default() };
        // Every row's compliance is its own, α = (1.001e-3·h²)·w along the row; a tangent takes its normal's ρ
        // (FRICTION-O rule 5: k_t = 1/(1/ρ + α_t)).
        let rb = body.rot.transpose() * Vec3::new(j[3], j[4], j[5]);
        let p = body.principal;
        let w = body.inv_m + (rb.x * rb.x) / p.x + (rb.y * rb.y) / p.y + (rb.z * rb.z) / p.z;
        let mu = 1.0 / w;
        let alpha = (CONTACT_COMPLIANCE as f32 * h2) / mu;
        let (rho, rho_h) = if eq.kind == Kind::Normal {
            // CONTACT-O's start force, max(m·g, λ_prev): from float32 inputs the float64 product and max round to the same
            // float32 as max(f32(m·g), λ_prev). A new contact stops its approach in float32 (`new_contact_order`).
            let new_contact = eq.lagged <= 0.0 && new_contact_order();
            let force = if !new_contact { eq.force as f32 } else {
                ((eq.mass * f64::from(body.g)) as f32).max((mu * (row.target - dot(&j, &body.vt))) * rate)
            };
            // DebugSimPrimalPenaltyMax caps the start penalty at 1e9; the effective mass still floors it (CONTACT-O, force-cap).
            // P = clamp(750F)·f32(1/240²), and the dual step's ρh is P times the exact step rate (60 at 60 Hz), not f32(ρ)·h:
            // fitted on the 0.2³ box at the floor (bfs59), c323, and dc2/bd1 first activations (dual updates, FLOAT-O.md).
            let p = (PENALTY as f32 * force).clamp(PENALTY_FLOOR as f32, PENALTY_MAX as f32) * (1.0 / (FINE * FINE) as f32);
            let (penalty, floor) = (if new_contact { p * (rate * rate) } else { p / h2 }, mu / h2);
            if penalty >= floor { (penalty, p * rate) } else { (floor, floor * h) }
        } else {
            let n = k - if eq.kind == Kind::Tangent { 1 } else { 2 };
            let normal = &eqs[body_rows[n]];
            let own = if normal.lagged == 0.0 { body.cold } else { body.warm };
            if own {
                // FRICTION-O's tangent penalty (`share_tangent_penalties`): the tangents take min(Penalty·max(m·g,
                // |F_t|), PenaltyMax)/240², F_t the friction force the pair carried (none on a new contact, which keeps
                // the cold law's expression bit for bit with the cap appended), floored by their own effective mass,
                // not the normal's penalty. With the normal's, a 0.6 ball landing at 199 stud/s across the floor
                // (tunnelling/projectile-velocity-write f39) left at vx −174.196 and spin 151.49 against Studio's
                // −175.527 and 143.72 (the float64 solve: −175.527). Both tangents' warm forces come from `eqs`: the
                // second's row is not built yet when the first is.
                let carried = (normal.lagged != 0.0).then(|| {
                    let warm_force = |r: usize| (eqs[body_rows[r]].mu / dt) as f32;
                    warm_force(n + 1).hypot(warm_force(n + 2))
                });
                tangent_rho(normal.mass, body.g, carried, body.cold_cap, mu, h, rate)
            } else { (rows[n].rho, rows[n].rho_h) }
        };
        let sc = 1.0 / (1.0 + rho * alpha);
        (row.rho, row.rho_h, row.sc, row.k) = (rho, rho_h, sc, (rho * sc) * h2);
        rows.push(row);
    }
    let (m, vt) = (body.m, body.vt);
    let mut v = body.v0;
    let mut hess = [[0.0f32; 6]; 6];
    if let Some(record) = record.as_deref_mut() { record.push((v, rows.iter().map(|row| row.lam).collect())); }
    for _ in 0..DUAL_ITERATIONS * stride {
        for t in rows.as_chunks_mut::<3>().0 { project(t, &v, false); }
        let mut grad = [0.0f32; 6];
        for c in 0..3 { grad[c] = m * (v[c] - vt[c]); }
        let spin = body.inertia * Vec3::new(v[3] - vt[3], v[4] - vt[4], v[5] - vt[5]);
        grad[3..6].copy_from_slice(&spin.to_array());
        for row in rows.iter() {
            if row.p == 0.0 { continue; }
            let hp = h * row.p;
            for (g, &j) in grad.iter_mut().zip(&row.j) { if j != 0.0 { *g -= j * hp; } }
        }
        for line in hess.iter_mut() { line.fill(0.0); }
        for row in rows.iter() {
            if row.weight == 0.0 { continue; }
            for (line, &ja) in hess.iter_mut().zip(&row.j) {
                let x = row.weight * ja;
                if x == 0.0 { continue; }
                for (cell, &jb) in line.iter_mut().zip(&row.j) { *cell += x * jb; }
            }
        }
        for (c, line) in hess.iter_mut().enumerate().take(3) { line[c] += m; }
        let inertia = body.inertia.to_cols_array_2d();
        for (c, column) in inertia.iter().enumerate() { for (r, &x) in column.iter().enumerate() { hess[3 + r][3 + c] += x; } }
        let rhs: [f32; 6] = std::array::from_fn(|c| -grad[c]);
        let Some(x) = ldlt(&hess, rhs) else { break };
        for c in 0..6 { v[c] += x[c]; }
        for t in rows.as_chunks_mut::<3>().0 { project(t, &v, true); }
        if let Some(record) = record.as_deref_mut() { record.push((v, rows.iter().map(|row| row.lam).collect())); }
    }
    for (&e, row) in body_rows.iter().zip(&rows) {
        forces[e] = row.lam;
        eqs[e].mu = f64::from(row.lam) * dt;
    }
    v
}

/// One contact point (normal, tangent, tangent): the projected forces at `v`. With `update`, they become the rows'
/// multipliers (the dual step); otherwise they are the Newton step's forces and Hessian weights. Either way the tangents
/// are bounded by the normal's force at `v`.
fn project(t: &mut [Row32], v: &[f32; 6], update: bool) {
    let normal = t[0].trial(v).max(0.0);
    // FRICTION-O rule 6: the disc radius is μ·p_n with p_n the normal's force at this iterate.
    let bound = t[0].friction * normal;
    let y = [t[1].trial(v), t[2].trial(v)];
    let size = (y[0] * y[0] + y[1] * y[1]).sqrt();
    // FRICTION-O rule 7: the stick test comes first, so an unloaded pair at rest sticks with its stiffness.
    let (tangent, scale) = if size <= bound { (y, 1.0) } else if bound <= 0.0 { ([0.0, 0.0], 0.0) } else {
        let s = bound / size;
        ([y[0] * s, y[1] * s], s)
    };
    if update {
        // The stored normal force is capped at 1e9 (Studio's at_global_cap); the next Newton step's p is not.
        t[0].lam = normal.min(PENALTY_MAX as f32);
        t[1].lam = tangent[0];
        t[2].lam = tangent[1];
    } else {
        t[0].p = normal;
        t[0].weight = t[0].k;
        t[1].p = tangent[0];
        t[2].p = tangent[1];
        t[1].weight = t[1].k * scale;
        t[2].weight = t[2].k * scale;
    }
}

/// Whether a float32 island's position stage takes Studio's float32 order (kill switch `R_ENGINE_NG_FLOAT32_POSITION=0`).
pub(super) fn position_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_NG_FLOAT32_POSITION, &ON, |v| !matches!(v, Some("0" | "off")))
}

/// A body of a float32 island, for its position stage: the solver mass, the principal inertia and frame, and the world
/// inertia.
#[derive(Clone, Copy)]
pub(super) struct Pose32 { pub m: f32, pub principal: Vec3, pub rot: Mat3, pub inertia: Mat3 }

/// Studio's float32 position stage for an island of contact rows only, each body alone (Direct_BlockDiagonal): one
/// Newton step from no correction, built as the velocity stage's. Fitted on solver-probes/pen-recovery's 13 single-body
/// position stages, the correction u (from Studio's inertial_term_after = ½·W·u²) and its logged residual |grad|/W both
/// exact on all 13:
/// - weights W = m^0.3 and the inertia scaled by W·20/m (as the float64 stage); per row `w = 1/W + Σ (Rᵀ(r×n))ᵢ²/Iᵢ`,
///   `P = max(min(750·F, 1e9)/240², 1/w)` with F = max(force, m·g), `ρ = P·rate²`, `α = c_pos·(h²·w)`,
///   `sc = 1/(1 + ρ·α)`, `k = (ρ·sc)·h²`;
/// - a row with a shift pushes `p = (ρ·shift)·sc`; gradient `−J·(h·p)` row by row; Hessian W and the inertia, then
///   `Σ k·JᵀJ`; an LDLᵀ with each pivot inverted once and multiplied (dividing misses one of the 13 by an ulp).
///
/// Returns each body's correction velocity, as Studio writes it.
pub(super) fn position(rows: &[Eq], bodies: &[Pose32], g: f64, dt: f64) -> Vec<[f32; 6]> {
    let stride = (dt * FINE).round().max(1.0);
    let (h, rate) = (stride as f32 / FINE as f32, FINE as f32 / stride as f32);
    let h2 = h * h;
    let compliance = CONTACT_POSITION_COMPLIANCE as f32;
    bodies.iter().enumerate().map(|(l, body)| {
        let weight = (f64::from(body.m).powf(POSITION_EXPONENT)) as f32;
        let scale = (weight * POSITION_ANGULAR as f32) / body.m;
        let principal = body.principal * scale;
        let inertia = (body.inertia * scale).to_cols_array_2d();
        let mut hess = [[0.0f32; 6]; 6];
        for (c, line) in hess.iter_mut().enumerate().take(3) { line[c] = weight; }
        for (c, column) in inertia.iter().enumerate() { for (r, &x) in column.iter().enumerate() { hess[3 + r][3 + c] += x; } }
        let mut grad = [0.0f32; 6];
        for row in rows {
            let Some(side) = (0..2).find(|&side| row.local[side] != FIXED && row.local[side] as usize == l) else { continue };
            let j: [f32; 6] = std::array::from_fn(|c| row.j[side][c] as f32);
            let rb = body.rot.transpose() * Vec3::new(j[3], j[4], j[5]);
            let w = 1.0 / weight + (rb.x * rb.x) / principal.x + (rb.y * rb.y) / principal.y + (rb.z * rb.z) / principal.z;
            let force = row.force.max(row.mass * g) as f32;
            let p = ((PENALTY as f32 * force).min(PENALTY_MAX as f32) / (FINE * FINE) as f32).max(1.0 / w);
            let rho = p * (rate * rate);
            let sc = 1.0 / (1.0 + rho * (compliance * (h2 * w)));
            let k = (rho * sc) * h2;
            // The row's float32 position target as Studio forms it where the row has one (`Eq::shift32`).
            let shift = if row.shift32 != 0.0 { row.shift32 } else { row.shift as f32 };
            if shift != 0.0 {
                let hp = h * ((rho * shift) * sc);
                for (g, &jc) in grad.iter_mut().zip(&j) { if jc != 0.0 { *g -= jc * hp; } }
            }
            for (line, &ja) in hess.iter_mut().zip(&j) {
                let x = k * ja;
                if x == 0.0 { continue; }
                for (cell, &jb) in line.iter_mut().zip(&j) { *cell += x * jb; }
            }
        }
        ldlt_inverse_pivots(&hess, grad.map(|g| -g)).unwrap_or([0.0; 6])
    }).collect()
}

/// `ldlt` with each pivot inverted once and multiplied, as Studio's position stage solves.
#[allow(clippy::needless_range_loop, clippy::neg_cmp_op_on_partial_ord)]
fn ldlt_inverse_pivots(a: &[[f32; 6]; 6], b: [f32; 6]) -> Option<[f32; 6]> {
    let mut l = [[0.0f32; 6]; 6];
    let mut inv = [0.0f32; 6];
    let mut d = [0.0f32; 6];
    for j in 0..6 {
        let mut s = a[j][j];
        for k in 0..j { s -= l[j][k] * l[j][k] * d[k]; }
        if !(s > 0.0) { return None; }
        d[j] = s;
        inv[j] = 1.0 / s;
        for i in j + 1..6 {
            let mut s = a[i][j];
            for k in 0..j { s -= l[i][k] * l[j][k] * d[k]; }
            l[i][j] = s * inv[j];
        }
    }
    let mut z = [0.0f32; 6];
    for i in 0..6 {
        let mut s = b[i];
        for k in 0..i { s -= l[i][k] * z[k]; }
        z[i] = s;
    }
    let mut x = [0.0f32; 6];
    for i in (0..6).rev() {
        let mut s = z[i] * inv[i];
        for k in i + 1..6 { s -= l[k][i] * x[k]; }
        x[i] = s;
    }
    Some(x)
}

/// Dense LDLᵀ: `L D Lᵀ x = b` with a unit lower `L`, each sum accumulated in index order and each pivot divided once.
/// Studio 0.749's single-body iterates (3×1×2 boxes of nine materials, residues 0 and 3) fit it: a decoupled axis moves by
/// `−grad/H` in one rounding, where a Cholesky's `(−grad·r)·r` lands an ulp off (first contact steps 3/406 → 77/406
/// iterates, later steps 34/62 → 41/62 solves, slide lanes 163/172 → 167/172); the creep traces' outputs are unchanged.
#[allow(clippy::needless_range_loop, clippy::neg_cmp_op_on_partial_ord)]
fn ldlt(a: &[[f32; 6]; 6], b: [f32; 6]) -> Option<[f32; 6]> {
    let mut l = [[0.0f32; 6]; 6];
    let mut d = [0.0f32; 6];
    for j in 0..6 {
        let mut s = a[j][j];
        for k in 0..j { s -= l[j][k] * l[j][k] * d[k]; }
        if !(s > 0.0) { return None; }
        d[j] = s;
        for i in j + 1..6 {
            let mut s = a[i][j];
            for k in 0..j { s -= l[i][k] * l[j][k] * d[k]; }
            l[i][j] = s / d[j];
        }
    }
    let mut z = [0.0f32; 6];
    for i in 0..6 {
        let mut s = b[i];
        for k in 0..i { s -= l[i][k] * z[k]; }
        z[i] = s;
    }
    let mut x = [0.0f32; 6];
    for i in (0..6).rev() {
        let mut s = z[i] / d[i];
        for k in i + 1..6 { s -= l[k][i] * x[k]; }
        x[i] = s;
    }
    Some(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// nextgen/mod.rs's write-back (CONTACT-O rule 1): the inertial velocity plus the solve's change, each in float32.
    fn write_back(base: f64, v: f64) -> f32 { base as f32 + (v - base) as f32 }

    /// Studio 0.749, a 3×2×3 box (0.7 density) settling on a floor at 60 Hz, residue 3 (FLOAT-O trace c323a): from the
    /// first contact step's output and force, the next steps publish vy −17695, −17690, −17690, then −17689 (·2^-22)
    /// for good, with Studio's per-corner forces. A float64 solve gives −17689 from the second step on.
    #[test]
    fn studio_resting_creep_alternates_after_the_first_contact_step() {
        let u = 2f32.powi(-22);
        let m = 18.0 * 0.7f32;
        let moments = Vec3::new(4.0 + 9.0, 9.0 + 9.0, 9.0 + 4.0) / 12.0;
        let principal = moments * m;
        let h = 4.0f32 / 240.0;
        let (mut out, mut force) = (-22084.0 * u, f32::from_bits(0x4440_e2b5));
        assert_eq!(force, 771.542_3);
        let expect = [(-17695.0, 618.227_7), (-17690.0, 618.030_15), (-17690.0, 618.029_97), (-17689.0, 618.029_97), (-17689.0, 618.029_97)];
        for (step, &(vy, lam)) in expect.iter().enumerate() {
            let mut eqs = Vec::new();
            for (rx, rz) in [(1.5, 1.5), (1.5, -1.5), (-1.5, 1.5), (-1.5, -1.5)] {
                let row = |kind: Kind, j: [f64; 6]| Eq { body: [FIXED, 0], local: [FIXED, 0], j: [[0.0; 6], j],
                    mu: if kind == Kind::Normal { f64::from(force) * f64::from(h) } else { 0.0 }, friction: 0.5, mass: f64::from(m),
                    lagged: f64::from(force), force: f64::from((m * 196.2f32).max(force)), active: false,
                    ..super::super::tests::equation(kind, false, 0.0) };
                eqs.push(row(Kind::Normal, [0.0, 1.0, 0.0, -rz, 0.0, rx]));
                eqs.push(row(Kind::Tangent, [1.0, 0.0, 0.0, 0.0, rz, 1.0]));
                eqs.push(row(Kind::TangentSecond, [0.0, 0.0, 1.0, -1.0, -rx, 0.0]));
            }
            let mut rows = Vec::new();
            assert!(split(&eqs, 1, &mut rows) && qualifies(&eqs, &rows[0], Mat3::from_diagonal(principal)));
            let mut forces = vec![0.0; eqs.len()];
            let vt = out + ((-196.2f32 * m) * h) * (1.0 / m);
            let body = Body32 { m, inv_m: 1.0 / m, inertia: Mat3::from_diagonal(principal), principal, rot: Mat3::IDENTITY,
                vt: [0.0, vt, 0.0, 0.0, 0.0, 0.0], v0: [0.0, out, 0.0, 0.0, 0.0, 0.0], g: 196.2, cold: true,
                warm: true, cold_cap: true };
            let v = solve(&mut eqs, &rows[0], &body, 4, &mut forces, None);
            out = write_back(f64::from(vt), f64::from(v[1]));
            force = forces[0];
            assert_eq!((out / u, force), (vy, lam), "step {}", step + 3);
            assert!(forces.iter().step_by(3).all(|&f| f == force));
        }
    }

    /// FRICTION-O's heavy-body probe in float32: a new contact's weight penalty Penalty·m·g is capped at PenaltyMax, a
    /// contact under the cap keeps the cold law's own rounding, and the row's effective mass still floors it.
    #[test]
    fn a_new_contact_caps_its_tangent_penalty_at_penalty_max() {
        let (g, h, rate) = (196.2f32, 4.0f32 / 240.0, 60.0f32);
        let unit = 1.0 / (FINE * FINE) as f32;
        let weight = |mass: f64| PENALTY as f32 * (mass * f64::from(g)) as f32;
        let rho = |p: f32| (p / (h * h), p * rate);
        // Just above the cap: PenaltyMax; R_ENGINE_COLD_TANGENT_CAP=0 leaves the weight uncapped.
        assert!(weight(7000.0) > PENALTY_MAX as f32);
        assert_eq!(tangent_rho(7000.0, g, None, true, 1.0, h, rate), rho(PENALTY_MAX as f32 * unit));
        assert_eq!(tangent_rho(7000.0, g, None, false, 1.0, h, rate), rho(weight(7000.0) * unit));
        // Just below: the cold law's own float32 value, bit for bit, either way.
        assert!(weight(6700.0) < PENALTY_MAX as f32);
        assert_eq!(tangent_rho(6700.0, g, None, true, 1.0, h, rate), rho(weight(6700.0) * unit));
        assert_eq!(tangent_rho(6700.0, g, None, true, 1.0, h, rate), tangent_rho(6700.0, g, None, false, 1.0, h, rate));
        // An effective mass over the capped penalty: the floor still wins.
        let mu = 131_072.0f32;
        assert!(PENALTY_MAX as f32 * unit < mu);
        let floor = mu / (h * h);
        assert_eq!(tangent_rho(7000.0, g, None, true, mu, h, rate), (floor, floor * h));
        // A warm contact's cap does not depend on the switch.
        assert_eq!(tangent_rho(2.0, g, Some(1e7), false, 1.0, h, rate), rho(PENALTY_MAX as f32 * unit));
    }

    /// The fitted property of the solve: a decoupled axis moves by `b/H` in one rounding, and a non-positive pivot stops it.
    #[test]
    fn ldlt_moves_a_decoupled_axis_in_one_rounding() {
        let h = [3.0f32, 7.0, 0.1, 12.6, 1e-3, 47.099_995];
        let b = [1.0f32, -2.5, 0.3, 17689.0 * 2f32.powi(-22), -9.81, 1e5];
        let mut a = [[0.0f32; 6]; 6];
        for (i, &hi) in h.iter().enumerate() { a[i][i] = hi; }
        let x = ldlt(&a, b).unwrap();
        for ((x, b), h) in x.iter().zip(b).zip(h) { assert_eq!(*x, b / h); }
        a[2][2] = 0.0;
        assert!(ldlt(&a, b).is_none());
    }

    /// Studio 0.749, solver-probes/pen-recovery (traced): a 2×2×2 box (5.6) overlapping a floor on its four corners. Its
    /// position stage's correction, decoded from Studio's inertial_term_after = ½·m^0.3·u², at 240 Hz (0.3 deep at
    /// birth) and at 60 Hz as it rises out, for the float32 position target `f32(f32(depth − 0.05)·0.1)`. The birth step
    /// is a new contact, fitted here but gated off in `position_stage` for now (its impact force, see there).
    #[test]
    fn studio_position_stage_corrects_a_box_out_of_the_floor() {
        let m = 5.6f32;
        let principal = Vec3::splat(m * 8.0 / 12.0);
        let body = Pose32 { m, principal, rot: Mat3::IDENTITY, inertia: Mat3::from_diagonal(principal) };
        for (stride, shift, studio) in [(1.0, 0.024_999_997, 5.744_75), (4.0, 0.001_545_019_1, 0.088_757_49), (4.0, 0.000_956_614, 0.054_955_084)] {
            let rows: Vec<Eq> = [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)].iter().map(|&(rx, rz)| Eq {
                body: [FIXED, 0], local: [FIXED, 0], j: [[0.0; 6], [0.0, 1.0, 0.0, -rz, 0.0, rx]], mass: f64::from(m),
                shift: f64::from(shift as f32), shift32: shift as f32, ..super::super::tests::equation(Kind::Normal, false, 0.0) }).collect();
            let u = position(&rows, &[body], f64::from(196.2f32), stride / 240.0);
            assert_eq!(u[0][1], studio as f32, "stride {stride}");
            assert_eq!(u[0][0], 0.0);
        }
    }

}

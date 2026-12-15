use glam::{DMat3, DVec3};

use super::{Eq, Kind, Write, FIXED};
use crate::world::physics::rows::Row;

/// Studio 0.749, nextgen-mech/shelf-pivot-control and limb-socket-control. During the velocity
/// solve an offset point advances by h(v + w×r) + ½h² w×(w×r). In the free socket's first
/// coarse kick this leaves 4.4e-6 stud/s of relative point speed; rotating r exactly leaves 0.044.
pub(super) struct AngularPoint {
    lever: DVec3,
    half_turn: DVec3,
    pub(super) quadratic: DVec3,
}

impl AngularPoint {
    pub(super) fn new(lever: DVec3, spin: DVec3, dt: f64) -> Self {
        let half_turn = spin * (0.5 * dt);
        let linear = spin.cross(lever);
        let quadratic = half_turn.cross(linear);
        Self { lever, half_turn, quadratic }
    }

    /// Transpose of the point-velocity derivative with respect to spin. In the free socket
    /// this predicts the angular impulses per unit mass within 1.3e-6 on both moving ends.
    pub(super) fn angular_impulse(&self, impulse: DVec3) -> DVec3 {
        self.lever.cross(impulse) + self.lever * self.half_turn.dot(impulse)
            + impulse * self.half_turn.dot(self.lever) - self.half_turn * (2.0 * self.lever.dot(impulse))
    }
}

fn outer(a: DVec3, b: DVec3) -> DMat3 {
    DMat3::from_cols(a * b.x, a * b.y, a * b.z)
}

/// Positive eigenvalues of (p·r)I − (p rᵀ + r pᵀ)/2. This is the angular Hessian
/// of the loaded point, with the impulse signed for this endpoint. The eigenvectors
/// are the sum and difference of the two unit vectors and their common perpendicular.
fn positive_curvature(lever: DVec3, impulse: DVec3) -> DMat3 {
    let length = lever.length();
    let magnitude = impulse.length();
    if length == 0.0 || magnitude == 0.0 { return DMat3::ZERO; }
    let r = lever / length;
    let p = impulse / magnitude;
    let cosine = r.dot(p).clamp(-1.0, 1.0);
    let scale = length * magnitude;
    if cosine < 0.0 {
        let difference = r - p;
        return outer(difference, difference) * (0.25 * scale * (1.0 + cosine) / (1.0 - cosine));
    }
    let sum = r + p;
    let signed = DMat3::IDENTITY * cosine - (outer(r, p) + outer(p, r)) * 0.5;
    (signed + outer(sum, sum) * (0.25 * (1.0 - cosine) / (1.0 + cosine))) * scale
}

pub(super) struct Pivot {
    at: usize,
    levers: [DVec3; 2],
    target: [f64; 3],
}

impl Pivot {
    /// The solver trace's replay input: the first row's index, each end's lever and the target.
    pub(super) fn dump(&self) -> serde_json::Value {
        let v = |d: DVec3| [d.x, d.y, d.z].map(super::trace::exact);
        serde_json::json!({ "at": self.at, "levers": self.levers.map(v), "target": self.target.map(super::trace::exact) })
    }

    pub(super) fn collect(out: &mut Vec<Self>, eqs: &mut [Eq], rows: &[Row]) {
        let mut at = 0;
        while at < eqs.len() {
            let first = at;
            at += 1;
            if !std::mem::take(&mut eqs[first].curved) { continue; }
            let Some(block) = eqs.get_mut(first..first + 3) else { break };
            let Write::Row(index) = block[0].write else { continue };
            let index = index as usize;
            let head = &rows[index];
            if !head.pivot_start || head.error.is_none() { continue; }
            // Row::pivot supplies these exact signed world axes. Rotated row bases keep their original Jacobians.
            if !block.iter().enumerate().all(|(axis, eq)| {
                matches!(eq.write, Write::Row(i) if i as usize == index + axis)
                    && eq.kind == Kind::Bounded && eq.owner == block[0].owner && eq.block == block[0].block
                    && eq.local == block[0].local && eq.lo == f64::NEG_INFINITY && eq.hi == f64::INFINITY
                    && rows[index + axis].bodies == head.bodies && rows[index + axis].error.is_some()
                    && rows[index + axis].jacobian[1].linear == glam::Vec3::AXES[axis]
                    && rows[index + axis].jacobian[0].linear == -glam::Vec3::AXES[axis]
            }) { continue; }
            at = first + 3;
            // Jω = r×n. The three world-axis rows contain all three components of each lever.
            let levers = std::array::from_fn(|side| {
                let r = DVec3::new(block[1].j[side][5], block[2].j[side][3], block[0].j[side][4]);
                if side == 0 { -r } else { r }
            });
            if levers == [DVec3::ZERO; 2] { continue; }
            for eq in block.iter_mut() { eq.curved = true; }
            out.push(Self { at: first, levers, target: std::array::from_fn(|i| block[i].target) });
        }
    }

    pub(super) fn linearize(&self, eqs: &mut [Eq], velocities: &[[f64; 6]], dt: f64) {
        let block = &mut eqs[self.at..self.at + 3];
        let mut target = DVec3::from_array(self.target);
        for side in 0..2 {
            let local = block[0].local[side];
            if local == FIXED || self.levers[side] == DVec3::ZERO { continue; }
            let v = velocities[local as usize];
            let point = AngularPoint::new(self.levers[side], DVec3::new(v[3], v[4], v[5]), dt);
            let sign = if side == 0 { -1.0 } else { 1.0 };
            // At this iterate J(w)w includes the quadratic term twice. Move one copy to
            // the target so Jv-target still evaluates the original point velocity.
            target += sign * point.quadratic;
            for (eq, axis) in block.iter_mut().zip(DVec3::AXES) {
                eq.j[side][3..].copy_from_slice(&(sign * point.angular_impulse(axis)).to_array());
            }
        }
        for (eq, target) in block.iter_mut().zip(target.to_array()) { eq.target = target; }
    }

    pub(super) fn add_stiffness(pivots: &[Self], eqs: &[Eq], dt: f64, mut add: impl FnMut(usize, usize, usize, f64)) {
        for pivot in pivots {
            let block = &eqs[pivot.at..pivot.at + 3];
            let impulse = DVec3::new(block[0].p, block[1].p, block[2].p);
            if impulse == DVec3::ZERO { continue; }
            for (side, &body) in block[0].local.iter().enumerate() {
                if body == FIXED || pivot.levers[side] == DVec3::ZERO { continue; }
                let signed = if side == 0 { -impulse } else { impulse };
                let matrix = positive_curvature(pivot.levers[side], signed) * dt;
                for (col, column) in matrix.to_cols_array_2d().iter().enumerate() {
                    for (row, &value) in column.iter().enumerate() { add(body as usize, 3 + row, 3 + col, value); }
                }
            }
        }
    }

    /// Higher-order terms omitted by the loaded XYZ point matrix on a Newton step.
    /// For trial fraction s the residual is exactly C + s Jd + s² q.
    fn step_work(&self, eqs: &[Eq], delta: &[f64], dt: f64) -> [f64; 3] {
        let block = &eqs[self.at..self.at + 3];
        let mut slope = DVec3::ZERO;
        let mut remainder = DVec3::ZERO;
        for (side, &body) in block[0].local.iter().enumerate() {
            if body == FIXED { continue; }
            let at = 6 * body as usize;
            let linear = DVec3::from_slice(&delta[at..]);
            let spin = DVec3::from_slice(&delta[at + 3..]);
            let sign = if side == 0 { -1.0 } else { 1.0 };
            slope += sign * linear;
            for axis in 0..3 {
                slope[axis] += spin.dot(DVec3::from_slice(&block[axis].j[side][3..]));
            }
            remainder += sign * spin.cross(spin.cross(self.levers[side]));
        }
        remainder *= 0.5 * dt;
        let mut work = [0.0; 3];
        for (axis, eq) in block.iter().enumerate() {
            let q = remainder[axis];
            // The matrix already bounds the quadratic term −p·q.
            work[1] += eq.k * slope[axis] * q;
            work[2] += 0.5 * eq.k * q * q;
        }
        work
    }

    /// Backtrack a Newton step against the pivots' omitted higher-order work. Returns whether it cut the step, so the
    /// caller can skip that iteration's dual update (see [`dual_after_cut`]).
    pub(super) fn limit_step(pivots: &[Self], eqs: &[Eq], rhs: &[f64], delta: &mut [f64], dt: f64) -> bool {
        if pivots.is_empty() { return false; }
        let mut work = [0.0; 3];
        for pivot in pivots {
            for (sum, value) in work.iter_mut().zip(pivot.step_work(eqs, delta, dt)) { *sum += value; }
        }
        if work == [0.0; 3] { return false; }
        let descent: f64 = rhs.iter().zip(delta.iter()).map(|(r, d)| r * d).sum();
        let fraction = super::linear::step_fraction(descent, work);
        if fraction == 0.0 {
            delta.fill(0.0);
        } else if fraction < 1.0 {
            for v in delta { *v *= fraction; }
        }
        fraction < 1.0
    }

    pub(super) fn restore(&self, eqs: &mut [Eq], rows: &[Row]) {
        for (eq, target) in eqs[self.at..self.at + 3].iter_mut().zip(self.target) {
            let Write::Row(i) = eq.write else { unreachable!() };
            for side in 0..2 {
                if eq.local[side] != FIXED {
                    let angular = rows[i as usize].jacobian[side].angular.as_dvec3();
                    eq.j[side][3..].copy_from_slice(&angular.to_array());
                }
            }
            eq.target = target;
            eq.curved = false;
        }
    }
}

/// Whether a Newton step that [`Pivot::limit_step`] cut still runs its dual update. Off: a cut step leaves the primal
/// iterate short of the step the multipliers were linearised for, and updating them there inflates them solve after
/// solve. characters/socket-ragdoll (world phase 0, 2026-12-05), whose six-body island is cut 5 to 18 times around the
/// f22 motor-to-socket switch: with the cut and the update it peaks at 11.7 studs on this base and at NaN under the
/// current-impulse friction disc; with no limit it goes NaN at f22 on this base (one cut there has work 3.2e6 against
/// descent 7.6e4, so the limit is needed); with the cut and no update it stays under 10 studs throughout (peak 8.25).
/// Kill switch: R_ENGINE_PIVOT_DUAL_AFTER_CUT=1 restores the update.
pub(super) fn dual_after_cut() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_PIVOT_DUAL_AFTER_CUT, &ON, dual_after_cut_requested)
}

fn dual_after_cut_requested(value: Option<&str>) -> bool { value == Some("1") }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nextgen_dual_update_after_a_cut_step_is_off_unless_requested() {
        // characters/socket-ragdoll blows up when the multipliers keep updating after a cut step (see dual_after_cut).
        assert!(!dual_after_cut_requested(None));
        assert!(!dual_after_cut_requested(Some("0")));
        assert!(!dual_after_cut_requested(Some("")));
        assert!(dual_after_cut_requested(Some("1")));
    }

    #[test]
    fn nextgen_loaded_point_bounds_the_second_directional_derivative() {
        let lever = DVec3::new(0.3, -0.5, 0.8);
        for impulse in [2.0 * lever, -3.0 * lever, DVec3::new(1.0, 0.25, -0.5), DVec3::new(-1.0, -0.25, 0.5)] {
            let positive = positive_curvature(lever, impulse);
            for direction in [DVec3::X, DVec3::Y, DVec3::Z, lever, impulse, lever.cross(impulse)] {
                let signed = -impulse.dot(direction.cross(direction.cross(lever)));
                let applied = direction.dot(positive * direction);
                assert!(applied + 1e-14 >= signed.max(0.0));
            }
            let transverse = lever.cross(impulse);
            let expected = lever.dot(impulse).max(0.0) * transverse.length_squared();
            assert!((transverse.dot(positive * transverse) - expected).abs() < 1e-14);
        }
        assert_eq!(positive_curvature(DVec3::X, DVec3::X) * DVec3::Z, DVec3::Z);
        assert_eq!(positive_curvature(DVec3::X, -DVec3::X), DMat3::ZERO);
    }
}

use glam::DVec3;
use super::{Eq, FIXED, Kind, Local, NextGen, outer, point::AngularPoint};
use crate::world::physics::rows::DistanceGeometry;

pub(super) struct ActiveDistance {
    at: usize,
    geometry: DistanceGeometry,
    axis: DVec3,
    inverse_radius: f64,
    sign: f64,
    transverse: [[[f64; 6]; 2]; 3],
    rows: usize,
    curvature: f64,
    start_j: [[f64; 6]; 2],
    start_target: f64,
}

impl ActiveDistance {
    /// The solver trace's replay input: every field, the geometry as the solve read it.
    pub(super) fn dump(&self) -> serde_json::Value {
        use super::trace::exact;
        let d = |d: DVec3| [d.x, d.y, d.z].map(exact);
        let f = |v: glam::Vec3| d(v.as_dvec3());
        let g = &self.geometry;
        let six = |j: &[f64; 6]| j.map(exact);
        serde_json::json!({
            "at": self.at, "axis": d(self.axis), "inverseRadius": exact(self.inverse_radius), "sign": exact(self.sign),
            "transverse": self.transverse.map(|t| t.each_ref().map(six)), "rows": self.rows, "curvature": exact(self.curvature),
            "startJ": self.start_j.each_ref().map(six), "startTarget": exact(self.start_target),
            "geometry": { "gap": f(g.gap), "arms": g.arms.map(f), "motion": g.motion.map(|(l, a)| [f(l), f(a)]), "target": exact(f64::from(g.target)) },
        })
    }

    pub(super) fn new(at: usize, geometry: &DistanceGeometry, eq: &Eq, dt: f64) -> Self {
        let gap = geometry.gap.as_dvec3();
        let inverse_radius = gap.length_recip();
        let axis = gap * inverse_radius;
        let (tangents, rows) = transverse_basis(axis);
        let transverse = tangents.map(|tangent| {
            std::array::from_fn(|end| {
                let t = if end == 0 { -tangent } else { tangent };
                let angular = geometry.arms[end].as_dvec3().cross(t);
                [t.x, t.y, t.z, angular.x, angular.y, angular.z]
            })
        });
        Self { at, geometry: *geometry, axis, inverse_radius, transverse, rows, curvature: dt * inverse_radius,
            sign: if eq.kind == Kind::Normal { -1.0 } else { 1.0 },
            start_j: eq.j, start_target: eq.target }
    }

    pub(super) fn update(&self, local: &Local, eqs: &mut [Eq], dt: f64) {
        let eq = &mut eqs[self.at];
        let mut relative = DVec3::ZERO;
        let mut rotational = DVec3::ZERO;
        let points: [_; 2] = std::array::from_fn(|side| {
            let (velocity, spin) = if eq.local[side] == FIXED {
                let (v, w) = self.geometry.motion[side];
                (v.as_dvec3(), w.as_dvec3())
            } else {
                let v = local.v[eq.local[side] as usize];
                (DVec3::new(v[0], v[1], v[2]), DVec3::new(v[3], v[4], v[5]))
            };
            let arm = self.geometry.arms[side].as_dvec3();
            let point = AngularPoint::new(arm, spin, dt);
            let motion = velocity + spin.cross(arm);
            let sign = if side == 0 { -1.0 } else { 1.0 };
            relative += sign * motion;
            rotational += sign * point.quadratic;
            point
        });
        let (gradient, radial) = radial_motion(self.axis, self.inverse_radius, relative, dt);
        for (side, point) in points.iter().enumerate() {
            if eq.local[side] == FIXED { continue; }
            let sign = if side == 0 { -self.sign } else { self.sign };
            let arm = self.geometry.arms[side].as_dvec3();
            let angular = point.angular_impulse(self.axis) + arm.cross(gradient - self.axis);
            eq.j[side][..3].copy_from_slice(&(sign * gradient).to_array());
            eq.j[side][3..].copy_from_slice(&(sign * angular).to_array());
        }
        // Jv is the derivative evaluated at this iterate. Shift the target so
        // Jv - target evaluates the signed change of radius at the same iterate.
        let speed = radial + self.axis.dot(rotational);
        eq.target = NextGen::jv(local, eq, &local.v) - self.sign * speed + f64::from(self.geometry.target);
    }

    /// The transverse point Jacobians factor the positive Hessian of
    /// axial tension, whose weight is impulse times dt / radius. With the
    /// projector rows the rope's rows are summed into one block per pair of
    /// ends before they reach the island's Hessian, so two mirrored ropes on
    /// one body (games/pendulum-cradle's paired hangers) add exactly opposite
    /// cross terms and leave its out-of-plane coupling exactly 0, as in Studio.
    pub(super) fn add_tension(&self, eqs: &[Eq], mut add: impl FnMut(usize, &Eq, Tension<'_>)) {
        let mut row = eqs[self.at];
        let tension = -self.sign * row.p;
        if tension <= 0.0 { return; }
        let weight = self.curvature * tension;
        if projector_rows() {
            let sums = tension_sums(&self.transverse[..self.rows], weight);
            add(self.at, &row, Tension::Blocks(&sums));
            return;
        }
        for j in &self.transverse[..self.rows] {
            row.j = *j;
            add(self.at, &row, Tension::Row(weight));
        }
    }

    pub(super) fn restore(&self, eqs: &mut [Eq]) {
        eqs[self.at].j = self.start_j;
        eqs[self.at].target = self.start_target;
    }

    fn step_remainder(&self, eq: &Eq, delta: &[f64], dt: f64) -> [f64; 3] {
        let mut relative = DVec3::ZERO;
        let mut rotation = DVec3::ZERO;
        let mut slope = 0.0;
        for (end, &body) in eq.local.iter().enumerate() {
            if body == FIXED { continue; }
            let at = 6 * body as usize;
            let linear = DVec3::from_slice(&delta[at..at + 3]);
            let spin = DVec3::from_slice(&delta[at + 3..at + 6]);
            let arm = self.geometry.arms[end].as_dvec3();
            let sign = if end == 0 { -1.0 } else { 1.0 };
            relative += sign * (linear + spin.cross(arm));
            rotation += sign * spin.cross(spin.cross(arm));
            slope += eq.j[end].iter().zip(&delta[at..at + 6]).map(|(j, d)| j * d).sum::<f64>();
        }
        let tangent = relative - self.axis * self.axis.dot(relative);
        let angular = self.sign * (0.5 * dt) * self.axis.dot(rotation);
        let remainder = self.sign * 0.5 * self.curvature * tangent.length_squared() + angular;
        // The tension matrix already includes the positive transverse term.
        // The row potential has slope -p and its impulse has Lipschitz constant k.
        [(-eq.p * angular).max(0.0), eq.k * (slope * remainder).abs(), 0.5 * eq.k * remainder * remainder]
    }
}

/// Bound the unmodelled work of the quadratic distance residual along the
/// Newton direction. The second through fourth powers result from squaring
/// the scalar residual in the augmented potential, including at a cable catch.
pub(super) fn step_fraction(distances: &[ActiveDistance], eqs: &[Eq], rhs: &[f64], delta: &[f64], dt: f64) -> f64 {
    if distances.is_empty() { return 1.0; }
    let mut error = [0.0; 3];
    for row in distances {
        let terms = row.step_remainder(&eqs[row.at], delta, dt);
        for (total, term) in error.iter_mut().zip(terms) { *total += term; }
    }
    if error == [0.0; 3] { return 1.0; }
    let descent: f64 = rhs.iter().zip(delta).map(|(g, d)| g * d).sum();
    if !descent.is_finite() || descent <= 0.0 || error.iter().any(|e| !e.is_finite()) { return 0.0; }
    let [quadratic, cubic, quartic] = error;
    let mut fraction = 1.0;
    while fraction * (quadratic + fraction * (cubic + fraction * quartic)) > (1.0 - 0.5 * fraction) * descent {
        fraction *= 0.5;
    }
    fraction
}

/// A distance row's tension Hessian as it reaches the island's Hessian: one
/// transverse row at a time (R_ENGINE_DISTANCE_PROJECTOR=0), or the rope's rows
/// already summed into one 6x6 block per pair of ends, [side][side].
pub(super) enum Tension<'a> { Row(f64), Blocks(&'a [[[f64; 36]; 2]; 2]) }

/// Every transverse row's `weight * J[a]^T J[b]`, summed per pair of ends
/// before anything else is added to them.
fn tension_sums(transverse: &[[[f64; 6]; 2]], weight: f64) -> [[[f64; 36]; 2]; 2] {
    let mut sums = [[[0.0; 36]; 2]; 2];
    for j in transverse {
        for (a, blocks) in sums.iter_mut().enumerate() {
            for (b, block) in blocks.iter_mut().enumerate() { outer(block, weight, &j[a], &j[b]); }
        }
    }
    sums
}

/// Second-order distance derivative measured on the centred rod and single-bob hangers.
/// The rows whose outer products sum to the projector I - a a^T off the axis.
/// By default these are the projected unit axes, e_i - a_i a, so an axis with
/// no component along a world axis couples nothing into it: a pendulum swinging
/// in the xy plane keeps z exactly 0, as Studio 0.749 does (L3-CONSTRAINTS §6,
/// cradle-tangent-start). R_ENGINE_DISTANCE_PROJECTOR=0 restores the two
/// any_orthonormal_vector tangents, whose cross terms cancel only to rounding.
fn transverse_basis(axis: DVec3) -> ([DVec3; 3], usize) {
    if projector_rows() {
        let a = axis.to_array();
        (std::array::from_fn(|i| DVec3::from_array(std::array::from_fn(|k| f64::from(u8::from(i == k)) - a[i] * a[k]))), 3)
    } else {
        let tangent = axis.any_orthonormal_vector();
        ([tangent, axis.cross(tangent), DVec3::ZERO], 2)
    }
}

pub(super) fn projector_rows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::env_track::cached(crate::env_track::Key::R_ENGINE_DISTANCE_PROJECTOR, &ON, |value| value != Some("0"))
}

fn radial_motion(axis: DVec3, inverse_radius: f64, velocity: DVec3, dt: f64) -> (DVec3, f64) {
    let radial = axis.dot(velocity);
    let transverse = velocity - radial * axis;
    let scale = dt * inverse_radius;
    (axis + scale * transverse, radial + 0.5 * scale * transverse.length_squared())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projector_rows_span_the_transverse_plane_without_leaving_it() {
        // cradle-tangent-start: a bob swinging in the xy plane, Studio keeps pz exactly 0.
        let axis = DVec3::new(0.199562967, -7.0, 0.0).normalize();
        let (rows, n) = transverse_basis(axis);
        assert_eq!(n, 3);
        let mut sum = [[0.0f64; 3]; 3];
        for t in &rows[..n] {
            for i in 0..3 { for k in 0..3 { sum[i][k] += t[i] * t[k]; } }
        }
        let a = axis.to_array();
        for i in 0..3 {
            for k in 0..3 {
                let projector = f64::from(u8::from(i == k)) - a[i] * a[k];
                assert!((sum[i][k] - projector).abs() < 1e-15, "{i}{k}");
            }
        }
        // Exact zeros: nothing couples the z direction to x or y.
        for i in 0..2 { assert_eq!((sum[i][2], sum[2][i]), (0.0, 0.0)); }
        assert_eq!(rows[2], DVec3::Z);
    }

    #[test]
    fn mirrored_ropes_leave_no_out_of_plane_coupling() {
        // games/pendulum-cradle: Bob1 (released at 42 degrees) hangs from two ropes at z = -1.5 and 1.5.
        // Studio keeps its pz exactly 0. Added one row at a time, the two ropes' cross terms cancel
        // only to rounding; summed per rope first, they cancel exactly.
        let bob = DVec3::new(-5.353044850870866, 6.054841396180846, 0.0);
        let rows = |z: f64| {
            let gap = bob - DVec3::new(0.0, 12.0, z);
            let (tangents, n) = transverse_basis(gap * gap.length_recip());
            tangents[..n].iter()
                .map(|t| [[-t.x, -t.y, -t.z, 0.0, 0.0, 0.0], [t.x, t.y, t.z, 0.0, 0.0, 0.0]])
                .collect::<Vec<[[f64; 6]; 2]>>()
        };
        let (left, right) = (rows(-1.5), rows(1.5));
        let weight = 0.37;
        let coupling = |h: &[f64; 36]| [h[2], h[8], h[12], h[13]];
        let mut by_row = [0.0; 36];
        for j in left.iter().chain(&right) { outer(&mut by_row, weight, &j[1], &j[1]); }
        assert_ne!(coupling(&by_row), [0.0; 4], "the per-row sum should show the rounding this guards against");
        let mut grouped = [0.0; 36];
        for rope in [&left, &right] {
            let sums = tension_sums(rope, weight);
            for (cell, s) in grouped.iter_mut().zip(&sums[1][1]) { *cell += s; }
        }
        assert_eq!(coupling(&grouped), [0.0; 4]);
        for k in [0, 1, 6, 7, 14] { assert!((grouped[k] - by_row[k]).abs() < 1e-15, "{k}"); }
    }

    #[test]
    fn grouped_tension_matches_the_per_row_hessian_between_two_free_bodies() {
        // A rope between two dynamic bodies, both ends off their centres: the grouped blocks must equal the
        // per-row outer products in the diagonal and the off-diagonal block, with the ends in either local
        // order, on the block path and on the dense path. A transposed off block would break the symmetry.
        let (ra, rb) = (DVec3::new(0.3, -0.45, 0.2), DVec3::new(-0.25, 0.4, 0.35));
        let (tangents, n) = transverse_basis(DVec3::new(0.62, -0.71, 0.33).normalize());
        let rows: Vec<[[f64; 6]; 2]> = tangents[..n].iter().map(|t| {
            let (wa, wb) = (ra.cross(*t), rb.cross(*t));
            [[-t.x, -t.y, -t.z, -wa.x, -wa.y, -wa.z], [t.x, t.y, t.z, wb.x, wb.y, wb.z]]
        }).collect();
        let weight = 0.37;
        let sums = tension_sums(&rows, weight);
        let close = |a: &[f64], b: &[f64], what: &str| for (k, (x, y)) in a.iter().zip(b).enumerate() {
            assert!((x - y).abs() <= 1e-15 * x.abs().max(1.0), "{what}[{k}]: {x} vs {y}");
        };
        for local in [[0, 1], [1, 0]] {
            let mut row = Eq { body: local, local, ..super::super::tests::equation(Kind::Bounded, true, 1.0) };
            let blank = || super::super::Blocks { diag: vec![[0.0; 36]; 2], off: vec![[0.0; 36]; 1], ..Default::default() };
            let (mut grouped, mut by_row) = (blank(), blank());
            grouped.add_sums(0, &row, &sums);
            let (mut dense, mut dense_by_row) = (vec![0.0; 144], vec![0.0; 144]);
            NextGen::add_sums(&mut dense, 12, &row, &sums);
            for j in &rows {
                row.j = *j;
                by_row.add(0, &row, &row, weight);
                NextGen::add_outer(&mut dense_by_row, 12, &row, &row, weight);
            }
            let off = &by_row.off[0];
            assert!((0..36).any(|k| (off[k] - off[6 * (k % 6) + k / 6]).abs() > 1e-3), "the off block should not be symmetric");
            for b in 0..2 { close(&grouped.diag[b], &by_row.diag[b], &format!("{local:?} diag {b}")); }
            close(&grouped.off[0], off, &format!("{local:?} off"));
            close(&dense, &dense_by_row, &format!("{local:?} dense"));
            let transposed: Vec<f64> = (0..144).map(|k| dense[12 * (k % 12) + k / 12]).collect();
            close(&dense, &transposed, &format!("{local:?} dense symmetry"));
        }
    }

    #[test]
    fn swinging_bob_uses_the_second_order_distance_derivative() {
        // The centre-hanger and paired-hanger controls each have one coarse
        // start at PH2. Positions are relative to the pin at (0, 15, 0).
        let gap = DVec3::new(-4.21989584, 9.41497612 - 15.0, 0.0);
        let free = DVec3::new(1.5753262, -1.1917305 - 196.2 / 60.0, 0.0);
        let observed = DVec3::new(3.1402998, -2.34977531, 0.0);
        let (gradient, elongation) = radial_motion(gap.normalize(), gap.length_recip(), observed, 1.0 / 60.0);
        assert!(elongation.abs() < 0.000002);
        assert!((free - observed).normalize().distance(gradient.normalize()) < 0.000002);
        assert!(gap.normalize().dot(observed).abs() > 0.018);
    }

    #[test]
    fn pure_axial_motion_keeps_its_signed_speed_at_large_radius() {
        for speed in [-5.0, 0.0, 5.0] {
            let (axis, radial_speed) = radial_motion(DVec3::X, 0.00001, DVec3::X * speed, 1.0 / 240.0);
            assert_eq!(axis, DVec3::X);
            assert!((radial_speed - speed).abs() < 1e-12);
        }
    }
}

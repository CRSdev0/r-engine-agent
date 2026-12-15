//! Where a Blockcast's (or a block Shapecast's) box touches a box it hits, as a playing client reports the hit Position: the
//! witness of a GJK ray cast in the shape of Bullet's btSubsimplexConvexCast. Measured (Studio 0.747, client and server:
//! tools/parity/probes/query_edges.luau, 30 Blockcasts onto and beside a box's faces, axis-aligned, turned 15, 30 and 45 degrees,
//! onto a turned box, with negative sides down and sideways): this cast reproduces all 30 Positions to four decimals, where the
//! ratio of the centres (each centre divided by its projected half extents) matches only the axis-aligned ones.
//!
//! The cast box A moves along r against the still box B. The first v is A's support against r less B's along r; each step takes
//! w = A's support against v less B's along v, moved with A to the cast so far (lambda r), advances lambda by -v.w / v.r when
//! v.w > 0, adds w's start to the simplex and reduces the simplex to the subset whose hull holds the point closest to the origin
//! (Johnson's sub-algorithm). It stops at |v|^2 <= 1e-4. The Position is that subset's B supports weighted by its barycentric
//! weights. A box's support takes its + half extent on an axis square to the direction (a - tie misses 5 of the 30).
//!
//! The cast only places the Position: the hit, its Distance and its Normal stay with the separating-axis sweep (query.rs
//! sweep_boxes), which reports the exact contact and the rule that a part touched only at the start or the end is missed.

use glam::DVec3;

/// A box: its centre, unit axes and half extents (0 along a flat side)
pub(super) struct CastBox {
    pub centre: DVec3,
    pub axes: [DVec3; 3],
    pub half: DVec3,
}

impl CastBox {
    /// Its corner furthest along `d`, + on an axis square to it
    fn support(&self, d: DVec3) -> DVec3 {
        let mut corner = DVec3::ZERO;
        for (i, axis) in self.axes.iter().enumerate() {
            let sign = if axis.dot(d) < 0.0 { -1.0 } else { 1.0 };
            corner += *axis * (sign * self.half[i]);
        }
        self.centre + corner
    }
}

/// The client's hit Position for `a` cast along `motion` onto `b` (see the module); None when the cast leaves no simplex (it
/// starts within the stop distance) or turns away from `b`.
pub(super) fn witness(a: &CastBox, motion: DVec3, b: &CastBox) -> Option<DVec3> {
    const STOP: f64 = 1e-4;
    let r = motion;
    let mut lambda = 0.0;
    let mut v = a.support(-r) - b.support(r);
    // (each vertex: its supports' difference at the start, and B's support)
    let mut simplex: Vec<(DVec3, DVec3)> = Vec::with_capacity(5);
    let mut weights: Vec<f64> = Vec::new();
    let mut distance = v.length_squared();
    let mut steps = 0;
    while distance > STOP && steps < 32 {
        steps += 1;
        let on_b = b.support(v);
        let q = a.support(-v) - on_b;
        if lambda > 1.0 {
            return None;
        }
        let vw = v.dot(q + r * lambda);
        if vw > 0.0 {
            let vr = v.dot(r);
            if vr >= -1e-14 {
                return None;
            }
            lambda -= vw / vr;
        }
        if !simplex.iter().any(|&(p, _)| close(q, p)) {
            simplex.push((q, on_b));
        }
        let points: Vec<DVec3> = simplex.iter().map(|&(p, _)| p + r * lambda).collect();
        let (squared, closest, kept, subset) = closest_on_hull(&points)?;
        distance = squared;
        v = closest;
        simplex = subset.iter().map(|&i| simplex[i]).collect();
        weights = kept;
    }
    if weights.is_empty() {
        return None;
    }
    Some(simplex.iter().zip(&weights).fold(DVec3::ZERO, |sum, (&(_, on_b), &weight)| sum + on_b * weight))
}

/// numpy's allclose: every component within 1e-8 + 1e-5 |p| of `p`
fn close(q: DVec3, p: DVec3) -> bool {
    (q - p).abs().cmple(DVec3::splat(1e-8) + p.abs() * 1e-5).all()
}

/// Johnson's sub-algorithm by enumeration: of every subset of `points` (by size, then in lexicographic order) whose affine
/// hull's point closest to the origin has no weight below -1e-12, the first closest: its squared distance, the point, its
/// weights and the subset.
fn closest_on_hull(points: &[DVec3]) -> Option<(f64, DVec3, Vec<f64>, Vec<usize>)> {
    let mut best: Option<(f64, DVec3, Vec<f64>, Vec<usize>)> = None;
    for size in 1..=points.len() {
        for subset in combinations(points.len(), size) {
            let Some(weights) = affine_weights(&subset.iter().map(|&i| points[i]).collect::<Vec<_>>()) else { continue };
            if weights.iter().any(|&w| w < -1e-12) {
                continue;
            }
            let x = subset.iter().zip(&weights).fold(DVec3::ZERO, |sum, (&i, &w)| sum + points[i] * w);
            let squared = x.dot(x);
            if best.as_ref().is_none_or(|b| squared < b.0 - 1e-15) {
                best = Some((squared, x, weights, subset));
            }
        }
    }
    best
}

/// The weights (summing to 1) of the point of `p`'s affine hull closest to the origin; None when the hull is degenerate
fn affine_weights(p: &[DVec3]) -> Option<Vec<f64>> {
    let n = p.len() - 1;
    if n == 0 {
        return Some(vec![1.0]);
    }
    let edges: Vec<DVec3> = p[1..].iter().map(|&e| e - p[0]).collect();
    // (the normal equations g mu = -e . p0, solved by elimination with partial pivoting; an exact zero pivot is degenerate)
    let mut g: Vec<Vec<f64>> = (0..n).map(|i| (0..n).map(|j| edges[i].dot(edges[j])).chain([-edges[i].dot(p[0])]).collect()).collect();
    for col in 0..n {
        let pivot = (col..n).max_by(|&a, &b| g[a][col].abs().total_cmp(&g[b][col].abs()))?;
        if g[pivot][col] == 0.0 {
            return None;
        }
        g.swap(col, pivot);
        let (above, below) = g.split_at_mut(col + 1);
        let pivot_row = &above[col];
        for row in below.iter_mut() {
            let factor = row[col] / pivot_row[col];
            for (x, top) in row[col..=n].iter_mut().zip(&pivot_row[col..=n]) {
                *x -= factor * top;
            }
        }
    }
    let mut mu = vec![0.0; n];
    for row in (0..n).rev() {
        let tail: f64 = (row + 1..n).map(|k| g[row][k] * mu[k]).sum();
        mu[row] = (g[row][n] - tail) / g[row][row];
    }
    Some(std::iter::once(1.0 - mu.iter().sum::<f64>()).chain(mu).collect())
}

/// Every `size`-subset of `0..n` in lexicographic order
fn combinations(n: usize, size: usize) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let mut pick: Vec<usize> = (0..size).collect();
    loop {
        out.push(pick.clone());
        let Some(i) = (0..size).rev().find(|&i| pick[i] < n - size + i) else { return out };
        pick[i] += 1;
        for j in i + 1..size {
            pick[j] = pick[j - 1] + 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turned(centre: [f64; 3], size: [f64; 3], degrees: f64) -> CastBox {
        let (s, c) = degrees.to_radians().sin_cos();
        CastBox { centre: DVec3::from(centre), axes: [DVec3::new(c, 0.0, -s), DVec3::Y, DVec3::new(s, 0.0, c)], half: DVec3::from(size) / 2.0 }
    }

    #[test]
    fn a_turned_box_lands_where_a_client_reports_it() {
        // query_edges.luau "turned box 30": a 2 x 1 x 1 box turned 30 degrees about Y, cast down 20 from (302, 100, 301) onto a
        // 10 x 1 x 10 wall at y 90; the client reports 301.1091 90.5000 301.3576 (the centre ratio put it at 301.6350, 300.8427)
        let wall = turned([300.0, 90.0, 300.0], [10.0, 1.0, 10.0], 0.0);
        let at = witness(&turned([302.0, 100.0, 301.0], [2.0, 1.0, 1.0], 30.0), DVec3::new(0.0, -20.0, 0.0), &wall).unwrap();
        assert!((at - DVec3::new(301.1091, 90.5, 301.3576)).abs().max_element() < 5e-5, "{at}");
    }

    #[test]
    fn subsets_come_by_size_then_in_order() {
        assert_eq!(combinations(4, 2), [[0, 1], [0, 2], [0, 3], [1, 2], [1, 3], [2, 3]]);
        assert_eq!(combinations(3, 3), [[0, 1, 2]]);
    }
}

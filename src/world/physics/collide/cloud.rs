//! Construct the boundary of one decoded convex piece at load time. Coplanar triangles share one contact face.
use super::Hull;
use glam::{DVec2, DVec3, Vec3};
use std::collections::BTreeMap;

pub(super) fn outline(points: &[DVec3], indices: &[u32], normal: DVec3, tol: f64) -> Vec<u32> {
    outline_with_projection(points, indices, normal, tol, false)
}

fn outline_with_projection(points: &[DVec3], indices: &[u32], normal: DVec3, tol: f64, grid_basis: bool) -> Vec<u32> {
    let dominant = normal.abs().max_position();
    let u = normal.any_orthonormal_vector();
    let v = normal.cross(u);
    let at = |i: u32| {
        let p = points[i as usize];
        if grid_basis {
            // Dropping the dominant coordinate keeps exactly equal grid coordinates in the same sort column.
            DVec2::new(p[(dominant+1)%3], p[(dominant+2)%3] * normal[dominant].signum())
        } else { DVec2::new(p.dot(u), p.dot(v)) }
    };
    let mut ids = indices.to_vec();
    ids.sort_by(|&a, &b| {
        let a = at(a);
        let b = at(b);
        a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y))
    });
    ids.dedup();
    let turn = |i: u32, j: u32, k: u32| {
        let a = at(i);
        let b = at(j);
        let c = at(k);
        (b - a).perp_dot(c - a) > tol * (b - a).length()
    };
    let half = |iter: &mut dyn Iterator<Item = u32>| {
        let mut out = Vec::new();
        for i in iter {
            while out.len() >= 2 && !turn(out[out.len() - 2], out[out.len() - 1], i) {
                out.pop();
            }
            out.push(i);
        }
        out.pop();
        out
    };
    let mut boundary = half(&mut ids.iter().copied());
    boundary.extend(half(&mut ids.iter().rev().copied()));
    boundary
}

#[derive(Clone, Copy)]
struct Triangle {
    v: [u32; 3],
    n: DVec3,
}
fn triangle(p: &[DVec3], mut v: [u32; 3], inside: DVec3) -> Option<Triangle> {
    let [a, b, c] = v.map(|i| p[i as usize]);
    let mut n = (b - a).cross(c - a).try_normalize()?;
    if n.dot(inside - a) > 0.0 {
        n = -n;
        v.swap(1, 2);
    }
    Some(Triangle { v, n })
}

impl Hull {
    /// Build one unscaled piece from decoded local vertices. A flat polygon has two sides. Collinear and invalid inputs have no surface.
    pub fn from_points(input: &[Vec3]) -> Option<Self> {
        if input.len() < 3 || input.iter().any(|p| !p.is_finite()) {
            return None;
        }
        Self::build_cloud(input, false).or_else(|| Self::build_cloud(input, true))
    }

    fn build_cloud(input: &[Vec3], grid_basis: bool) -> Option<Self> {
        let mut verts = input.to_vec();
        verts.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)).then(a.z.total_cmp(&b.z)));
        verts.dedup();
        if verts.len() < 3 {
            return None;
        }
        let lo = verts.iter().fold(Vec3::splat(f32::INFINITY), |a, b| a.min(*b)).as_dvec3();
        let hi = verts.iter().fold(Vec3::splat(f32::NEG_INFINITY), |a, b| a.max(*b)).as_dvec3();
        let span = hi - lo;
        let s = DVec3::new(if span.x == 0.0 { 1.0 } else { span.x }, if span.y == 0.0 { 1.0 } else { span.y }, if span.z == 0.0 { 1.0 } else { span.z });
        let p: Vec<_> = verts.iter().map(|v| (v.as_dvec3() - lo) / s).collect();
        let ids: Vec<_> = (0..p.len() as u32).collect();
        let farthest = |score: &dyn Fn(DVec3) -> f64| *ids.iter().max_by(|&&i, &&j| score(p[i as usize]).total_cmp(&score(p[j as usize]))).unwrap();
        let a = 0;
        let b = farthest(&|v| v.distance_squared(p[0]));
        let e = (p[b as usize] - p[0]).normalize();
        let c = farthest(&|v| (v - p[0]).cross(e).length_squared());
        let n = e.cross(p[c as usize] - p[0]).try_normalize()?;
        let d = farthest(&|v| n.dot(v - p[0]).abs());
        const TOL: f64 = 2e-8;
        if n.dot(p[d as usize] - p[0]).abs() <= TOL {
            let loop_ids = outline_with_projection(&p, &ids, n, TOL, grid_basis);
            if loop_ids.len() < 3 {
                return None;
            }
            let vertices: Vec<_> = loop_ids.iter().map(|&i| verts[i as usize]).collect();
            let normal = (n / s).normalize();
            let f: Vec<_> = (0..vertices.len() as u32).collect();
            let rev = f.iter().copied().rev().collect();
            let edges = (0..f.len()).map(|i| (f[i], f[(i + 1) % f.len()])).collect();
            let bounds = vertices.iter().fold(DVec3::ZERO, |a, b| a.max(b.as_dvec3().abs()));
            return Some(Self::with_boundary(vertices, vec![f, rev], vec![normal, -normal], edges, bounds));
        }
        let inside = [a, b, c, d].map(|i| p[i as usize]).iter().sum::<DVec3>() * 0.25;
        let mut faces = Vec::new();
        for v in [[a, b, c], [a, c, d], [a, d, b], [b, d, c]] {
            faces.push(triangle(&p, v, inside)?);
        }
        for &i in &ids {
            let point = p[i as usize];
            let mut rim = BTreeMap::new();
            faces.retain(|f| {
                if f.n.dot(point - p[f.v[0] as usize]) <= TOL {
                    return true;
                }
                for j in 0..3 {
                    let a = f.v[j];
                    let b = f.v[(j + 1) % 3];
                    let key = (a.min(b), a.max(b));
                    if rim.remove(&key).is_none() {
                        rim.insert(key, (a, b));
                    }
                }
                false
            });
            for (_, (a, b)) in rim {
                faces.push(triangle(&p, [a, b, i], inside)?);
            }
        }
        let mut used = vec![false; faces.len()];
        let mut polygons = Vec::new();
        for i in 0..faces.len() {
            if used[i] {
                continue;
            }
            let seed = faces[i];
            let base = p[seed.v[0] as usize];
            let mut coplanar = Vec::new();
            for (j, f) in faces.iter().enumerate().skip(i) {
                if used[j] || f.n.dot(seed.n) <= 0.0 {
                    continue;
                }
                if f.v.iter().all(|&k| seed.n.dot(p[k as usize] - base).abs() <= TOL) {
                    used[j] = true;
                    coplanar.extend(f.v);
                }
            }
            polygons.push(outline_with_projection(&p, &coplanar, seed.n, TOL, grid_basis));
        }
        // Remove interior and collinear input samples from the support mapping.
        let mut remap = vec![u32::MAX; verts.len()];
        let mut boundary = Vec::new();
        for f in &mut polygons {
            for i in f {
                let k = *i as usize;
                if remap[k] == u32::MAX {
                    remap[k] = boundary.len() as u32;
                    boundary.push(verts[k]);
                }
                *i = remap[k];
            }
        }
        Self::new(boundary, polygons)
    }
}

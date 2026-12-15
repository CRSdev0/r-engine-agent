//! Closest witnesses on the Minkowski difference. GJK supplies a separation certificate or an enclosing simplex.
//! EPA expands that simplex for the two curved pair families that have no finite set of separating axes.
use super::poly::Placed;
use glam::DVec3;

#[derive(Clone, Copy, Debug, Default)]
struct Vertex {
    p: DVec3,
    a: DVec3,
    b: DVec3,
}

fn support(a: Placed<'_>, b: Placed<'_>, n: DVec3) -> Vertex {
    let a = a.support(n);
    let b = b.support(-n);
    Vertex { p: a - b, a, b }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Witness {
    pub a: DVec3,
    pub b: DVec3,
    pub n: DVec3,
    pub depth: f64,
}

#[derive(Clone, Copy)]
struct Closest {
    weights: [f64; 4],
    p: DVec3,
}

fn triangle(a: DVec3, b: DVec3, c: DVec3) -> Option<[f64; 3]> {
    let e = b - a;
    let f = c - a;
    let n = e.cross(f);
    let sq = n.length_squared();
    if sq == 0.0 {
        return None;
    }
    let v = (-a).cross(f).dot(n) / sq;
    let w = e.cross(-a).dot(n) / sq;
    let u = 1.0 - v - w;
    (u >= -1e-14 && v >= -1e-14 && w >= -1e-14).then_some([u.max(0.0), v.max(0.0), w.max(0.0)])
}

fn tetra(a: DVec3, b: DVec3, c: DVec3, d: DVec3) -> Option<[f64; 4]> {
    let x = b - a;
    let y = c - a;
    let z = d - a;
    let t = -a;
    let det = x.dot(y.cross(z));
    if det.abs() <= 1e-15 * x.length() * y.length() * z.length() {
        return None;
    }
    let v = t.dot(y.cross(z)) / det;
    let w = x.dot(t.cross(z)) / det;
    let s = x.dot(y.cross(t)) / det;
    let u = 1.0 - v - w - s;
    (u.min(v).min(w).min(s) >= -1e-13).then_some([u, v, w, s])
}

/// Project the origin onto each simplex feature. Only positive barycentric coordinates survive the reduction.
fn closest(v: &[Vertex]) -> Closest {
    let mut best = Closest { p: v[0].p, weights: [1.0, 0.0, 0.0, 0.0] };
    let mut sq = best.p.length_squared();
    let mut keep = |p: DVec3, w: [f64; 4]| {
        let d = p.length_squared();
        if d < sq {
            sq = d;
            best = Closest { p, weights: w };
        }
    };
    for (i, a) in v.iter().enumerate() {
        let mut w = [0.0; 4];
        w[i] = 1.0;
        keep(a.p, w);
        for j in i + 1..v.len() {
            let b = v[j].p;
            let e = b - a.p;
            let d = e.length_squared();
            if d > 0.0 {
                let t = (-a.p).dot(e) / d;
                if t > 0.0 && t < 1.0 {
                    let mut w = [0.0; 4];
                    w[i] = 1.0 - t;
                    w[j] = t;
                    keep(e.cross(a.p.cross(e)) / d, w);
                }
            }
            for k in j + 1..v.len() {
                let c = v[k].p;
                if let Some([u, t, s]) = triangle(a.p, b, c) {
                    let mut w = [0.0; 4];
                    w[i] = u;
                    w[j] = t;
                    w[k] = s;
                    let n = (b - a.p).cross(c - a.p);
                    keep(n * (n.dot(a.p) / n.length_squared()), w);
                }
            }
        }
    }
    best
}

fn weighted(v: &[Vertex], w: [f64; 4]) -> (DVec3, DVec3) {
    v.iter().zip(w).fold((DVec3::ZERO, DVec3::ZERO), |(a, b), (p, t)| (a + p.a * t, b + p.b * t))
}

/// Single-precision interpolation of an edge is observable on a parallel cast. For a
/// six-stud sheet the nearest Z coordinate differs by 1.34e-7 studs in both native takes.
fn point_witness(simplex: &[Vertex], point: glam::Vec3, weights: [f64; 4]) -> glam::Vec3 {
    let mut active = simplex.iter().zip(weights).filter(|(_, w)| *w > 0.0);
    let Some((a, _)) = active.next() else { return point };
    let a = a.b.as_vec3();
    let Some((b, _)) = active.next() else { return a };
    if active.next().is_none() {
        let edge = b.b.as_vec3() - a;
        let length = edge.length_squared();
        if length == 0.0 { return a; }
        return a + edge * ((point - a).dot(edge) / length).clamp(0.0, 1.0);
    }
    simplex.iter().zip(weights).map(|(vertex, w)| vertex.b.as_vec3() * w as f32).sum()
}

/// Carry the convex target simplex across advances. The last separating axis gives the
/// measured approaching normal at an edge, including rays parallel to an explicit sheet.
pub(super) fn point_cast(target: Placed<'_>, start: DVec3, path: DVec3) -> Option<(f64, DVec3, DVec3)> {
    let (start, path) = (start.as_vec3(), path.as_vec3());
    let mut time = 0.0;
    let mut point = start;
    let mut axis = start - target.support(-path.as_dvec3()).as_vec3();
    let mut outward = glam::Vec3::ZERO;
    let mut simplex = [Vertex::default(); 4];
    let mut len = 0;
    for _ in 0..64 {
        let surface = target.support(axis.as_dvec3()).as_vec3();
        let separation = axis.dot(point - surface);
        let mut advanced = false;
        if separation > 0.0 {
            let toward = -axis.dot(path);
            if toward <= 0.0 { return None; }
            let next = time + separation / toward;
            if next >= 1.0 || !next.is_finite() { return None; }
            if next > time {
                time = next;
                point = start + path * time;
                outward = axis;
                advanced = true;
            }
        }
        let repeated = simplex[..len].iter().any(|vertex| vertex.b == surface.as_dvec3());
        if !repeated {
            if len == simplex.len() { return None; }
            simplex[len].b = surface.as_dvec3();
            len += 1;
        }
        for vertex in &mut simplex[..len] {
            vertex.p = (point - vertex.b.as_vec3()).as_dvec3();
        }
        let hit = |witness: glam::Vec3| (time > 0.0).then(|| (f64::from(time), outward.as_dvec3(), witness.as_dvec3()));
        if len == 4 && let Some(weights) = tetra(simplex[0].p, simplex[1].p, simplex[2].p, simplex[3].p) {
            return hit(point_witness(&simplex, point, weights));
        }
        let projection = closest(&simplex[..len]);
        let witness = point_witness(&simplex[..len], point, projection.weights);
        axis = point - witness;
        // The small-sheet and solid 0.747 cutoffs bracket sqrt(f32::EPSILON) within
        // 1.2e-8 studs. A repeated support with no separating gap also accepts the last
        // witness: single-precision interpolation makes this visible on larger sheets.
        if axis.length_squared() <= f32::EPSILON || (repeated && separation <= 0.0 && !advanced) {
            return hit(witness);
        }
        if repeated && !advanced { return None; }
        let mut count = 0;
        for i in 0..len {
            if projection.weights[i] > 0.0 {
                simplex[count] = simplex[i];
                count += 1;
            }
        }
        if count == 0 { return None; }
        len = count;
    }
    None
}

pub(super) fn query(a: Placed<'_>, b: Placed<'_>, margin: f64, separated: &mut bool) -> Option<Witness> {
    let eps = ((a.radius() + b.radius()) * 2e-12).max(1e-14);
    for start in [(b.center - a.center).normalize_or(DVec3::Y), DVec3::X, DVec3::Y, DVec3::Z, DVec3::ONE.normalize()] {
        let found = from_axis(a, b, margin, eps, start, separated);
        if found.is_some() || *separated { return found; }
    }
    None
}

fn from_axis(a: Placed<'_>, b: Placed<'_>, margin: f64, eps: f64, mut n: DVec3, separated: &mut bool) -> Option<Witness> {
    let mut simplex = [Vertex::default(); 4];
    simplex[0] = support(a, b, n);
    let mut len = 1;
    let mut last_n = n;
    for _ in 0..96 {
        if len == 4 && tetra(simplex[0].p, simplex[1].p, simplex[2].p, simplex[3].p).is_some() {
            return Some(epa(a, b, simplex, eps));
        }
        let projection = closest(&simplex[..len]);
        let distance = projection.p.length();
        let (wa, wb) = weighted(&simplex[..len], projection.weights);
        let mut count = 0;
        for i in 0..len {
            if projection.weights[i] > 0.0 {
                simplex[count] = simplex[i];
                count += 1;
            }
        }
        len = count;
        if distance <= eps {
            if let Some(seed) = seed(a, b, &simplex[..len], eps) {
                return Some(epa(a, b, seed, eps));
            }
            return Some(Witness { a: wa, b: wb, n: last_n, depth: 0.0 });
        }
        n = -projection.p / distance;
        last_n = n;
        let next = support(a, b, n);
        let lower = -n.dot(next.p);
        if lower > margin + eps {
            *separated = true;
            return None;
        }
        if distance - lower <= eps || simplex[..len].iter().any(|v| v.p.distance_squared(next.p) <= eps * eps * 0.01) {
            if distance <= margin + eps {
                return Some(Witness { a: wa, b: wb, n, depth: -distance });
            }
            // A repeated vertex gives an upper bound only. Try an enclosing tetrahedron, then a different starting axis.
            return seed(a, b, &simplex[..len], eps).map(|tetra| epa(a, b, tetra, eps));
        }
        simplex[len] = next;
        len += 1;
    }
    let proj = closest(&simplex[..len]);
    let (wa, wb) = weighted(&simplex[..len], proj.weights);
    let distance = proj.p.length();
    (distance <= margin + eps).then_some(Witness { a: wa, b: wb, n: -proj.p.normalize_or(-n), depth: -distance })
}

fn seed(a: Placed<'_>, b: Placed<'_>, simplex: &[Vertex], eps: f64) -> Option<[Vertex; 4]> {
    let mut verts = [Vertex::default(); 16];
    let mut len = simplex.len();
    verts[..len].copy_from_slice(simplex);
    let x = if len >= 2 { (verts[1].p - verts[0].p).normalize_or(DVec3::X) } else { DVec3::X };
    let mut y = x.any_orthonormal_vector();
    if len >= 3 {
        y = x.cross(verts[2].p - verts[0].p).normalize_or(y);
    }
    let z = x.cross(y);
    for d in [y, -y, z, -z, x, -x, (x + y + z), (-x - y + z), (-x + y - z), (x - y - z)] {
        let next = support(a, b, d);
        if verts[..len].iter().any(|v| v.p.distance_squared(next.p) <= eps * eps * 0.01) {
            continue;
        }
        // Test the new vertex against every triangle already available, including the original GJK simplex.
        for i in 0..len {
            for j in i + 1..len {
                for k in j + 1..len {
                    if tetra(verts[i].p, verts[j].p, verts[k].p, next.p).is_some() {
                        return Some([verts[i], verts[j], verts[k], next]);
                    }
                }
            }
        }
        verts[len] = next;
        len += 1;
    }
    None
}

#[derive(Clone, Copy, Default)]
struct Facet {
    v: [usize; 3],
    n: DVec3,
    h: f64,
    /// `verts[v[0]].p`, kept beside the plane so the visibility test reads one face record.
    origin: DVec3,
}

/// `f64::total_cmp` as a signed integer order, so the nearest-face scan compares plain integers.
fn order_key(h: f64) -> i64 {
    let bits = h.to_bits() as i64;
    bits ^ (((bits >> 63) as u64) >> 1) as i64
}

fn facet(v: [usize; 3], verts: &[Vertex], inside: DVec3) -> Option<Facet> {
    let [a, b, c] = v.map(|i| verts[i].p);
    let mut n = (b - a).cross(c - a).try_normalize()?;
    let mut v = v;
    if n.dot(inside - a) > 0.0 {
        v.swap(1, 2);
        n = -n;
    }
    Some(Facet { v, n, h: n.dot(a), origin: a })
}

fn result(f: Facet, faces: &[Facet], verts: &[Vertex], eps: f64) -> Witness {
    let tri = f.v.map(|i| verts[i]);
    let mut select = tri;
    let mut proj = closest(&tri);
    // A broad flat support face may have several coplanar triangles. The perpendicular foot belongs to only one.
    if proj.p.length() > f.h + eps {
        for other in faces {
            if (other.h - f.h).abs() > eps || other.n.dot(f.n) < 1.0 - 1e-10 {
                continue;
            }
            let tri = other.v.map(|i| verts[i]);
            let p = closest(&tri);
            if p.p.length_squared() < proj.p.length_squared() {
                select = tri;
                proj = p;
            }
        }
    }
    let (a, b) = weighted(&select, proj.weights);
    Witness { a, b, n: f.n, depth: f.h.max(0.0) }
}

const VERTICES: usize = 128;
const FACES: usize = 2 * VERTICES;

struct Polytope {
    vertices: [Vertex; VERTICES],
    faces: [Facet; FACES],
    /// `order_key(faces[i].h)` for the live faces.
    keys: [i64; FACES],
    rim: [(usize,usize); FACES],
}

thread_local! {
    static POLYTOPE: std::cell::RefCell<Polytope> = const { std::cell::RefCell::new(Polytope {
        vertices: [Vertex { p:DVec3::ZERO, a:DVec3::ZERO, b:DVec3::ZERO }; VERTICES],
        faces: [Facet { v:[0;3], n:DVec3::ZERO, h:0.0, origin:DVec3::ZERO }; FACES],
        keys: [0; FACES],
        rim: [(0,0); FACES],
    }) };
}

fn epa(a: Placed<'_>, b: Placed<'_>, seed: [Vertex; 4], eps: f64) -> Witness {
    // All reads are restricted to the live ranges. Each thread reuses the bounded work arrays.
    POLYTOPE.with_borrow_mut(|work| expand_polytope(a, b, seed, eps, work))
}

fn expand_polytope(a: Placed<'_>, b: Placed<'_>, seed: [Vertex;4], eps:f64, work: &mut Polytope) -> Witness {
    let Polytope { vertices: verts, faces, keys, rim } = work;
    verts[..4].copy_from_slice(&seed);
    let inside = seed.iter().map(|s| s.p).sum::<DVec3>() * 0.25;
    let mut len = 4;
    for (i, ids) in [[0, 1, 2], [0, 2, 3], [0, 3, 1], [1, 3, 2]].into_iter().enumerate() {
        faces[i] = facet(ids, verts, inside).unwrap();
        keys[i] = order_key(faces[i].h);
    }
    let eps = eps.max((a.radius() + b.radius()) * 1e-10);
    for next in 4..=VERTICES {
        // The first face with the least height, as `min_by(total_cmp)` picks it.
        let mut id = 0;
        for i in 1..len {
            if keys[i] < keys[id] {
                id = i;
            }
        }
        let near = faces[id];
        let vertex = support(a, b, near.n);
        if near.n.dot(vertex.p) - near.h <= eps || next == VERTICES || verts[..next].iter().any(|v| v.p.distance_squared(vertex.p) <= eps * eps * 1e-4) {
            return result(near, &faces[..len], verts, eps);
        }
        verts[next] = vertex;
        let mut edges = 0;
        let mut i = 0;
        while i < len {
            let f = faces[i];
            if f.n.dot(vertex.p - f.origin) <= eps * 0.02 {
                i += 1;
                continue;
            }
            for k in 0..3 {
                let edge = (f.v[k], f.v[(k + 1) % 3]);
                if let Some(j) = rim[..edges].iter().position(|&(a, b)| (b, a) == edge) {
                    edges -= 1;
                    rim[j] = rim[edges];
                } else {
                    if edges == FACES {
                        return result(near, &faces[..len], verts, eps);
                    }
                    rim[edges] = edge;
                    edges += 1;
                }
            }
            len -= 1;
            faces[i] = faces[len];
            keys[i] = keys[len];
        }
        if edges == 0 || len + edges > FACES {
            return result(near, &faces[..len], verts, eps);
        }
        for &(i, j) in &rim[..edges] {
            if let Some(f) = facet([i, j, next], verts, inside) {
                // Growing a convex set cannot reduce its inradius. A nearly collinear horizon triangle can otherwise turn inside out.
                if f.h < near.h - eps {
                    return result(near, &faces[..len], verts, eps);
                }
                faces[len] = f;
                keys[len] = order_key(f.h);
                len += 1;
            }
        }
        if len == 0 {
            return result(near, &[], verts, eps);
        }
    }
    unreachable!()
}

//! Sharp surfaces used by spatial queries. Collision cooking shrinks the physical core only.
use glam::{DVec3, Vec3};

use super::{Hull, Piece};
use crate::State;
use crate::world::query::{self, RaySurface, Shape, Solid};
use crate::world::physics::collide::{self, Pose, Shape as ColliderShape};

/// A ray crosses an explicit sheet from either side. Its two faces bound one polygon in a plane.
fn sheet_ray(hull: &Hull, o: DVec3, d: DVec3) -> Option<(f64, DVec3)> {
    let face = &hull.faces()[0];
    let vertex = |i: u32| hull.vertices()[i as usize].as_dvec3();
    let n = hull.normals()[0];
    let speed = d.dot(n);
    if speed == 0.0 {
        if (o - vertex(face[0])).dot(n) != 0.0 { return None; }
        // Both 0.747 flat-bounds takes entered a sheet along its own plane at the perimeter.
        let (mut enter, mut exit) = (f64::NEG_INFINITY, f64::INFINITY);
        let mut normal = DVec3::ZERO;
        let mut previous = vertex(*face.last()?);
        for &i in face {
            let next = vertex(i);
            let edge = (next - previous).cross(n);
            let distance = (o - previous).dot(edge);
            let rate = d.dot(edge);
            if rate < 0.0 {
                let t = -distance / rate;
                if t > enter { enter = t; normal = edge; }
            } else if rate > 0.0 {
                exit = exit.min(-distance / rate);
            } else if distance > 0.0 { return None; }
            if enter > exit { return None; }
            previous = next;
        }
        return (enter > 0.0 && enter < 1.0).then_some((enter, normal));
    }
    let time = (vertex(face[0]) - o).dot(n) / speed;
    if !(time > 0.0 && time < 1.0) { return None; }
    let point = o + d * time;
    let mut previous = vertex(*face.last()?);
    for &i in face {
        let next = vertex(i);
        if (next - previous).cross(point - previous).dot(n) < 0.0 { return None; }
        previous = next;
    }
    Some((time, if speed < 0.0 { n } else { -n }))
}

/// Intersect the ray with the original face planes. Keeping the per-part scale on the ray
/// preserves the shared vertices, polygon order and sharp boundary of every piece.
fn hull_ray(hull: &Hull, o: DVec3, d: DVec3) -> Option<(f64, DVec3)> {
    if hull.faces().len() == 2 { return sheet_ray(hull, o, d); }
    let (mut enter, mut exit) = (f64::NEG_INFINITY, f64::INFINITY);
    let mut normal = DVec3::ZERO;
    for (face, &n) in hull.faces().iter().zip(hull.normals()) {
        let distance = (o - hull.vertices()[face[0] as usize].as_dvec3()).dot(n);
        let speed = d.dot(n);
        if speed == 0.0 {
            if distance > 0.0 { return None; }
        } else {
            let time = -distance / speed;
            if speed < 0.0 && time > enter {
                enter = time;
                normal = n;
            } else if speed > 0.0 {
                exit = exit.min(time);
            }
            if enter > exit { return None; }
        }
    }
    (enter > 0.0 && enter < 1.0).then_some((enter, normal))
}

/// Fraction along the world ray and the part-local normal. In two 0.747 landing-scale takes,
/// the five-stud Hull sheet was hit at local Y 750; its physical core reaches Y 735.
pub(crate) fn intersect(state: &State, solid: &Solid, origin: Vec3, direction: Vec3) -> Option<RaySurface> {
    if let Shape::Box(half) = solid.shape {
        if let Some((geometry, tree, scale)) = super::ray_geometry(state, solid.part, half * 2.0) {
            let inverse = solid.frame.inverse();
            let scale = scale.as_dvec3();
            let o = inverse.transform_point3(origin).as_dvec3() / scale;
            let d = inverse.transform_vector3(direction).as_dvec3() / scale;
            let start = o * scale;
            let path = d * scale;
            if let Some(hit) = super::query::parallel_sheet_cast(&geometry, scale.as_vec3(), start, path) {
                let (time, normal, position) = hit?;
                return Some(RaySurface { time: time as f32, local_normal: normal.as_vec3(),
                    position: Some(solid.frame.transform_point3(position.as_vec3())) });
            }
            let (time, normal, position) = pieces_ray(&geometry, tree.as_deref(), scale, (o, d), (start, path), true)?;
            return Some(RaySurface { time: time as f32, local_normal: normal.as_vec3(),
                position: Some(solid.frame.transform_point3(position.as_vec3())) });
        }
        let physical = super::box_half(state, solid.part, half);
        if physical != half {
            let inverse = solid.frame.inverse();
            return query::ray_box(inverse.transform_point3(origin), inverse.transform_vector3(direction), physical).map(RaySurface::from);
        }
    }
    query::ray_solid(solid, origin, direction, 0.0).map(RaySurface::from)
}

/// The pieces' nearest hit on a ray: `start` + `path` in the part's scaled space, `o` + `d` the same ray in the pieces'
/// own coordinates (the fraction along it, the part-local normal and the point); none on a start inside or on one of
/// several pieces. With `cull` the pieces the ray cannot reach are left out ([`reach`]): the same answer, without each
/// piece's distance and cast for a ray that passes far from it (tests: a compound's every piece against its culled
/// ones); with a `tree` of the pieces as well ([`PieceTree`]), only the pieces under its nodes the ray or the start's
/// box test keeps are looked at, those tests the same, in the same order.
pub(super) fn pieces_ray(geometry: &[Piece], tree: Option<&PieceTree>, scale: DVec3, (o, d): (DVec3, DVec3), (start, path): (DVec3, DVec3), cull: bool) -> Option<(f64, DVec3, DVec3)> {
    let point = ColliderShape::Ball { r: 0.0 };
    let surface = |piece: &Piece| ColliderShape::Hull { hull: piece.hull.clone(), scale: scale.as_vec3() };
    // (finite numbers only: a node's box holds its pieces' boxes widened, and no test makes a NaN from them)
    let tree = tree.filter(|_| cull && scale.is_finite() && start.is_finite() && path.is_finite());
    let starts_in = |piece: &Piece| {
        piece.hull.faces().len() > 2
            && (!cull || {
                let (low, high) = reach(piece, scale, start, path);
                holds(low, high, start)
            })
            && collide::proximity(&point, &Pose::IDENTITY, start, &surface(piece), &Pose::IDENTITY)
                .is_some_and(|p| p.distance <= 0.0 || p.distance * p.distance <= f64::from(f32::EPSILON))
    };
    // Both native query-boundaries takes suppressed the entire union on a start
    // inside, on, or 0.0001 studs outside the first piece.
    if geometry.len() > 1 && match tree {
        Some(tree) => tree.holding(scale, start, path).into_iter().any(|index| starts_in(&geometry[index as usize])),
        None => geometry.iter().any(starts_in),
    } { return None; }
    let reaches = |piece: &&Piece| !cull || {
        let (low, high) = reach(piece, scale, start, path);
        meets(low, high, start, path)
    };
    let cast = |piece: &Piece| {
        let shape = surface(piece);
        if let Some(hit) = collide::point_cast(&shape, &Pose::IDENTITY, start, path) { return Some(hit); }
        // A finite crossing of the face planes also covers a grazing edge when the
        // support simplex stops at a repeated vertex before proving separation.
        let (t, n) = hull_ray(&piece.hull, o, d)?;
        let retreat = (t * 0.5).min(1e-5 / path.length());
        let before = start + path * (t - retreat);
        let normal = collide::proximity(&point, &Pose::IDENTITY, before, &shape, &Pose::IDENTITY)
            .filter(|near| near.distance > 0.0).map_or_else(|| (n / scale).normalize(), |near| near.normal);
        Some((t, normal, start + path * t))
    };
    let nearest = |a: &(f64, DVec3, DVec3), b: &(f64, DVec3, DVec3)| a.2.distance_squared(start).total_cmp(&b.2.distance_squared(start));
    match tree {
        Some(tree) => tree.met(scale, start, path).into_iter().map(|index| &geometry[index as usize]).filter(reaches).filter_map(cast).min_by(nearest),
        None => geometry.iter().filter(reaches).filter_map(cast).min_by(nearest),
    }
}

/// The pieces' boxes in a tree ([`pieces_ray`]): a ray looks at the pieces under the nodes whose widened boxes it meets
/// (or whose widened boxes hold its start), a node's box the smallest holding its pieces' (each piece's centre less and
/// plus its half size, as [`reach`] takes it). A widened box ([`reach_box`]) only grows with the box, and the slab test
/// ([`meets`]) and the start's ([`holds`]) pass a box holding one they pass, rounding and all: every piece whose own box
/// passes lies under nodes that pass. The pieces found are tested as before, in their order. Made for more than twice
/// [`PieceTree::LEAF`] pieces whose boxes are all finite, for a finite ray and scale (a NaN passes a test a node's box
/// would not).
pub(crate) struct PieceTree {
    /// Depth first: a node's first child right after it
    nodes: Vec<TreeNode>,
    /// The pieces' indices, a leaf's a run of them
    order: Vec<u32>,
}

struct TreeNode {
    low: Vec3,
    high: Vec3,
    /// A leaf's run of `order` (its first and its count); a node of two's second child (and a count of 0)
    first: u32,
    count: u32,
}

impl PieceTree {
    /// Pieces in a leaf at most
    const LEAF: usize = 4;

    pub(crate) fn new(pieces: &[Piece]) -> Option<Self> {
        if pieces.len() <= 2 * Self::LEAF {
            return None;
        }
        let boxes: Vec<(Vec3, Vec3)> = pieces.iter().map(|piece| (piece.centre - piece.half, piece.centre + piece.half)).collect();
        if !boxes.iter().all(|(low, high)| low.is_finite() && high.is_finite()) {
            return None;
        }
        let mut order: Vec<u32> = (0..pieces.len() as u32).collect();
        let mut nodes = Vec::with_capacity(pieces.len());
        Self::build(&boxes, &mut order, 0, &mut nodes);
        Some(Self { nodes, order })
    }

    /// The node over `order` (the tree's order from `first` on), its children after it: its index
    fn build(boxes: &[(Vec3, Vec3)], order: &mut [u32], first: usize, nodes: &mut Vec<TreeNode>) -> usize {
        let (low, high) = order.iter().fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(low, high), &index| {
            let (piece_low, piece_high) = boxes[index as usize];
            (low.min(piece_low), high.max(piece_high))
        });
        let at = nodes.len();
        nodes.push(TreeNode { low, high, first: first as u32, count: order.len() as u32 });
        if order.len() <= Self::LEAF {
            return at;
        }
        // (halved at the middle piece along the box's longest side, by the pieces' centres)
        let size = high - low;
        let axis = if size.x >= size.y && size.x >= size.z { 0 } else if size.y >= size.z { 1 } else { 2 };
        let centre = |index: u32| boxes[index as usize].0[axis] + boxes[index as usize].1[axis];
        order.sort_unstable_by(|&a, &b| centre(a).total_cmp(&centre(b)).then(a.cmp(&b)));
        let half = order.len() / 2;
        let (front, back) = order.split_at_mut(half);
        Self::build(boxes, front, first, nodes);
        let second = Self::build(boxes, back, first + half, nodes);
        nodes[at] = TreeNode { low, high, first: second as u32, count: 0 };
        at
    }

    /// The pieces under the leaves whose boxes `keep` keeps, with every node above them, in index order
    fn pieces(&self, keep: impl Fn(Vec3, Vec3) -> bool) -> Vec<u32> {
        let mut found = Vec::new();
        let mut stack = vec![0usize];
        while let Some(at) = stack.pop() {
            let node = &self.nodes[at];
            if !keep(node.low, node.high) {
                continue;
            }
            if node.count > 0 {
                found.extend_from_slice(&self.order[node.first as usize..(node.first + node.count) as usize]);
            } else {
                stack.push(node.first as usize);
                stack.push(at + 1);
            }
        }
        found.sort_unstable();
        found
    }

    /// The pieces under the nodes whose widened boxes the ray `start` + `path` meets, in index order
    pub(super) fn met(&self, scale: DVec3, start: DVec3, path: DVec3) -> Vec<u32> {
        self.pieces(|low, high| {
            let (low, high) = reach_box(low, high, scale, start, path);
            meets(low, high, start, path)
        })
    }

    /// The pieces under the nodes whose widened boxes hold the ray's start, in index order
    pub(super) fn holding(&self, scale: DVec3, start: DVec3, path: DVec3) -> Vec<u32> {
        self.pieces(|low, high| {
            let (low, high) = reach_box(low, high, scale, start, path);
            holds(low, high, start)
        })
    }
}

/// A piece's box in the part's scaled space, widened so that a start outside it is farther from the piece than the
/// start's inside test reaches (sqrt(f32::EPSILON), 0.000345 studs) and a ray that misses it is one no cast of the piece
/// hits: its hits lie on the piece, the f32 support cast's within that same tolerance and its rounding at the ray's
/// distances, which 0.01 studs and 1e-5 of the largest coordinate cover with room (a hundred-odd ulps). The pieces are
/// the plain hulls at the part's scale, as [`pieces_ray`] makes them: a cooked piece's box would be scaled by its core
/// fraction, widened by the contact rim and moved by its pose.
fn reach(piece: &Piece, scale: DVec3, start: DVec3, path: DVec3) -> (DVec3, DVec3) {
    reach_box(piece.centre - piece.half, piece.centre + piece.half, scale, start, path)
}

/// [`reach`] of the box `low`..`high` in the pieces' own coordinates (a tree node's: [`PieceTree`])
fn reach_box(low: Vec3, high: Vec3, scale: DVec3, start: DVec3, path: DVec3) -> (DVec3, DVec3) {
    let a = low.as_dvec3() * scale;
    let b = high.as_dvec3() * scale;
    let (low, high) = (a.min(b), a.max(b));
    let largest = start.abs().max((start + path).abs()).max(low.abs()).max(high.abs()).max_element();
    let margin = DVec3::splat(0.01 + 1e-5 * largest);
    (low - margin, high + margin)
}

/// Whether the box `low`..`high` holds `point` (its faces too)
fn holds(low: DVec3, high: DVec3, point: DVec3) -> bool {
    point.cmpge(low).all() && point.cmple(high).all()
}

/// Whether the segment `start` + `path` · [0, 1] meets the box `low`..`high` (a slab test; a ray of NaNs meets it).
fn meets(low: DVec3, high: DVec3, start: DVec3, path: DVec3) -> bool {
    let (mut enter, mut exit) = (0.0_f64, 1.0_f64);
    for axis in 0..3 {
        let (from, along) = (start[axis], path[axis]);
        if along == 0.0 {
            if from < low[axis] || from > high[axis] {
                return false;
            }
            continue;
        }
        let (near, far) = ((low[axis] - from) / along, (high[axis] - from) / along);
        let (near, far) = if near <= far { (near, far) } else { (far, near) };
        enter = enter.max(near);
        exit = exit.min(far);
        if enter > exit {
            return false;
        }
    }
    true
}

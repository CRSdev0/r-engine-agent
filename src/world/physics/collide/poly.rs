use super::{Pose, Shape};
use glam::{DMat3, DVec3, Vec3};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};
#[path = "cloud.rs"]
mod cloud;

const BOX_FACES: [&[u32]; 6] = [&[1, 5, 6, 2], &[0, 3, 7, 4], &[4, 7, 6, 5], &[0, 1, 2, 3], &[3, 2, 6, 7], &[0, 4, 5, 1]];
// Studio 0.747, query_wedges: the wedge's high edge is at +Z. The corner wedge has its apex at (+X,+Y,-Z).
const WEDGE_FACES: [&[u32]; 5] = [&[1, 5, 2], &[0, 3, 4], &[0, 1, 2, 3], &[3, 2, 5, 4], &[0, 4, 5, 1]];
const CORNER_FACES: [&[u32]; 5] = [&[1, 4, 2], &[0, 1, 2, 3], &[0, 4, 1], &[0, 3, 4], &[3, 2, 4]];
const BOX_EDGES: [(u32, u32); 12] = [(0, 1), (1, 2), (2, 3), (3, 0), (4, 5), (5, 6), (6, 7), (7, 4), (0, 4), (1, 5), (2, 6), (3, 7)];
const WEDGE_EDGES: [(u32, u32); 9] = [(0, 1), (1, 2), (2, 3), (3, 0), (0, 4), (1, 5), (2, 5), (3, 4), (4, 5)];
const CORNER_EDGES: [(u32, u32); 8] = [(0, 1), (1, 2), (2, 3), (3, 0), (0, 4), (1, 4), (2, 4), (3, 4)];

/// Face loops are kept in boundary order in one shared index buffer.
#[derive(Clone, Debug)]
pub struct HullFaces {
    indices: Box<[u32]>,
    offsets: Box<[usize]>,
}

impl HullFaces {
    fn pack(faces: Vec<Vec<u32>>) -> Self {
        let mut offsets = Vec::with_capacity(faces.len() + 1);
        let mut indices = Vec::with_capacity(faces.iter().map(Vec::len).sum());
        offsets.push(0);
        for face in faces {
            indices.extend_from_slice(&face);
            offsets.push(indices.len());
        }
        Self { indices: indices.into_boxed_slice(), offsets: offsets.into_boxed_slice() }
    }

    pub fn len(&self) -> usize {
        self.offsets.len() - 1
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = &[u32]> + DoubleEndedIterator {
        self.offsets.windows(2).map(|ends| &self.indices[ends[0]..ends[1]])
    }
}

impl std::ops::Index<usize> for HullFaces {
    type Output = [u32];

    fn index(&self, face: usize) -> &Self::Output {
        &self.indices[self.offsets[face]..self.offsets[face + 1]]
    }
}

/// A closed convex polyhedron. Indices address the original vertices and determine its contact features.
#[derive(Clone, Debug)]
pub struct Hull {
    vertices: Vec<Vec3>,
    faces: HullFaces,
    normals: Vec<DVec3>,
    edges: Vec<(u32, u32)>,
    directions: Vec<DVec3>,
    bounds: DVec3,
    projections: OnceLock<Box<[OnceLock<Arc<Hull>>; 7]>>,
}

impl Hull {
    /// A primitive projected onto two positive cast axes has a two-sided polygon boundary.
    pub(super) fn query_sheet(mut points: Vec<DVec3>, normal: DVec3) -> Self {
        points.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)).then(a.z.total_cmp(&b.z)));
        points.dedup();
        let indices: Vec<_> = (0..points.len() as u32).collect();
        let vertices: Vec<_> = cloud::outline(&points, &indices, normal, 0.0).into_iter().map(|i| points[i as usize].as_vec3()).collect();
        let face: Vec<_> = (0..vertices.len() as u32).collect();
        let back = face.iter().copied().rev().collect();
        let edges = face.iter().copied().zip(face.iter().copied().cycle().skip(1)).collect();
        let bounds = vertices.iter().fold(DVec3::ZERO, |b, p| b.max(p.as_dvec3().abs()));
        Self::with_boundary(vertices, vec![face, back], vec![normal, -normal], edges, bounds)
    }


    pub fn vertices(&self) -> &[Vec3] {
        &self.vertices
    }
    pub fn faces(&self) -> &HullFaces {
        &self.faces
    }
    pub fn normals(&self) -> &[DVec3] {
        &self.normals
    }
    pub fn edges(&self) -> &[(u32, u32)] {
        &self.edges
    }

    // Collapsing axes changes the boundary topology. The projected topology is shared once
    // per source hull and axis mask. Instance scale never enters the cached vertices.
    pub(super) fn projection(&self, mask: u32) -> Arc<Self> {
        let views = self.projections.get_or_init(|| Box::new(std::array::from_fn(|_| OnceLock::new())));
        views[mask as usize].get_or_init(|| {
            let axis = ((!mask) & 7).trailing_zeros() as usize;
            let n = DVec3::AXES[axis];
            let keep = glam::BVec3::new(mask & 1 != 0, mask & 2 != 0, mask & 4 != 0);
            let mut projected: Vec<_> = self.vertices.iter().map(|&v| Vec3::select(keep, v, Vec3::ZERO).as_dvec3()).collect();
            projected.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)).then(a.z.total_cmp(&b.z)));
            projected.dedup();
            let vertices: Vec<_> = if projected.len() <= 2 {
                projected.iter().map(|p| p.as_vec3()).collect()
            } else {
                let ids = (0..projected.len() as u32).collect::<Vec<_>>();
                cloud::outline(&projected, &ids, n, 0.0).into_iter().map(|i| projected[i as usize].as_vec3()).collect()
            };
            let bounds = vertices.iter().fold(DVec3::ZERO, |b, p| b.max(p.as_dvec3().abs()));
            if vertices.len() <= 2 {
                return Arc::new(Self::with_boundary(vertices, Vec::new(), Vec::new(), Vec::new(), bounds));
            }
            let face: Vec<_> = (0..vertices.len() as u32).collect();
            let back = face.iter().copied().rev().collect();
            let edges = face.iter().copied().zip(face.iter().copied().cycle().skip(1)).collect();
            Arc::new(Self::with_boundary(vertices, vec![face, back], vec![n, -n], edges, bounds))
        }).clone()
    }

    /// Faces list each convex boundary polygon in perimeter order. Either input winding is accepted.
    pub fn new(vertices: Vec<Vec3>, mut faces: Vec<Vec<u32>>) -> Option<Self> {
        if vertices.len() < 4 || faces.len() < 4 || vertices.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let center = vertices.iter().map(|v| v.as_dvec3()).sum::<DVec3>() / vertices.len() as f64;
        let bounds = vertices.iter().fold(DVec3::ZERO, |b, v| b.max(v.as_dvec3().abs()));
        let extent = vertices.iter().map(|v| v.as_dvec3().distance(center)).fold(0.0, f64::max);
        let tol = extent * 5e-7;
        let mut normals = Vec::with_capacity(faces.len());
        let mut incidence = BTreeMap::<(u32, u32), (usize, i32)>::new();
        for face in &mut faces {
            if face.len() < 3 || face.iter().any(|&i| i as usize >= vertices.len()) {
                return None;
            }
            let v = |i: u32| vertices[i as usize].as_dvec3();
            let start = v(face[0]);
            let mut normal = face[1..].windows(2).map(|p| (v(p[0]) - start).cross(v(p[1]) - start)).sum::<DVec3>().try_normalize()?;
            if normal.dot(start - center) < 0.0 {
                normal = -normal;
                face.reverse();
            }
            if face.iter().any(|&i| normal.dot(v(i) - start).abs() > tol)
                || vertices.iter().any(|p| normal.dot(p.as_dvec3() - start) > tol)
                || normal.dot(start - center) <= extent * 1e-13
            {
                return None;
            }
            for (i, &from) in face.iter().enumerate() {
                let to = face[(i + 1) % face.len()];
                let side = (v(to) - v(from)).cross(normal).try_normalize()?;
                if face.iter().any(|&j| side.dot(v(j) - v(from)) > tol) {
                    return None;
                }
                let count = incidence.entry((from.min(to), from.max(to))).or_default();
                count.0 += 1;
                count.1 += if from < to { 1 } else { -1 };
            }
            normals.push(normal);
        }
        if incidence.values().any(|&count| count != (2, 0)) {
            return None;
        }
        let coplanar = |i: usize, j: usize| {
            normals[i].dot(normals[j]) > 0.0
                && normals[i].cross(normals[j]).length_squared() <= 1e-24
                && normals[i].dot(vertices[faces[i][0] as usize].as_dvec3() - vertices[faces[j][0] as usize].as_dvec3()).abs() <= extent * 1e-12
        };
        if !(0..faces.len()).any(|i| (0..i).any(|j| coplanar(i, j))) {
            return Some(Self::with_boundary(vertices, faces, normals, incidence.into_keys().collect(), bounds));
        }
        // Triangles on one plane are one solver feature. A tessellation diagonal must never clip a resting contact patch.
        let points: Vec<_> = vertices.iter().map(|p| p.as_dvec3()).collect();
        let mut used = vec![false; faces.len()];
        let mut polygons = Vec::new();
        let mut planes = Vec::new();
        let mut edges = BTreeSet::new();
        for i in 0..faces.len() {
            if used[i] {
                continue;
            }
            let mut ids = faces[i].clone();
            for j in i + 1..faces.len() {
                if !used[j] && coplanar(i, j) {
                    used[j] = true;
                    ids.extend_from_slice(&faces[j]);
                }
            }
            let boundary = cloud::outline(&points, &ids, normals[i], extent * 1e-12);
            if boundary.len() < 3 {
                return None;
            }
            for (k, &a) in boundary.iter().enumerate() {
                let b = boundary[(k + 1) % boundary.len()];
                edges.insert((a.min(b), a.max(b)));
            }
            polygons.push(boundary);
            planes.push(normals[i]);
        }
        Some(Self::with_boundary(vertices, polygons, planes, edges.into_iter().collect(), bounds))
    }

    fn with_boundary(vertices: Vec<Vec3>, faces: Vec<Vec<u32>>, normals: Vec<DVec3>, edges: Vec<(u32, u32)>, bounds: DVec3) -> Self {
        let mut directions = Vec::<DVec3>::new();
        for &(i, j) in &edges {
            let d = vertices[j as usize].as_dvec3() - vertices[i as usize].as_dvec3();
            // Parallel edges stay parallel under every positive per-axis scale. Retain even slightly different directions.
            if directions.iter().all(|&e| e.cross(d) != DVec3::ZERO) {
                directions.push(d);
            }
        }
        Self { vertices, faces: HullFaces::pack(faces), normals, edges, directions, bounds, projections: OnceLock::new() }
    }
}

pub(super) fn edge(a: u32, b: u32) -> u32 {
    0x4000_0000 | ((a.min(b).wrapping_mul(0x9e37_79b1) ^ a.max(b).wrapping_mul(0x85eb_ca77)) & 0x3fff_ffff)
}
pub(super) fn face(i: usize) -> u32 {
    0x8000_0000 | i as u32
}

/// A body's orthonormal frame, with the face normals and scaled half-axes of a box or wedge computed once.
/// `Placed::normal` and `Placed::vertex` read these instead of recomputing the same products on every call.
pub(super) struct Frame {
    rot: DMat3,
    /// `rot * local_normal(i)` for a box, wedge or corner wedge.
    normals: [DVec3; 6],
    /// `rot.col(k) * half[k]`. A corner is the same product with signs flipped, and `x * -h` is `-(x * h)` exactly.
    axes: [DVec3; 3],
}

/// The orthonormal basis every placement uses: the pose's X axis, then Z across X and Y.
pub(super) fn orthonormal(pose: &Pose) -> DMat3 {
    let x = pose.rot.x_axis.as_dvec3().normalize();
    let z = x.cross(pose.rot.y_axis.as_dvec3()).normalize();
    DMat3::from_cols(x, z.cross(x), z)
}

impl Frame {
    pub fn new(shape: &Shape, pose: &Pose) -> Self {
        Self::with_rot(shape, orthonormal(pose))
    }

    pub fn with_rot(shape: &Shape, rot: DMat3) -> Self {
        let mut frame = Self { rot, normals: [DVec3::ZERO; 6], axes: [DVec3::ZERO; 3] };
        if let Shape::Box { half } | Shape::Wedge { half } | Shape::CornerWedge { half } = shape {
            let faces = if matches!(shape, Shape::Box { .. }) { 6 } else { 5 };
            for (i, n) in frame.normals.iter_mut().enumerate().take(faces) {
                *n = rot * local_normal(shape, i);
            }
            let h = half.as_dvec3();
            frame.axes = [rot.x_axis * h.x, rot.y_axis * h.y, rot.z_axis * h.z];
        }
        frame
    }
}

fn local_normal(shape: &Shape, i: usize) -> DVec3 {
    match shape {
        Shape::Box { .. } => [DVec3::X, DVec3::NEG_X, DVec3::Y, DVec3::NEG_Y, DVec3::Z, DVec3::NEG_Z][i],
        Shape::Wedge { half } => match i {
            0 => DVec3::X,
            1 => DVec3::NEG_X,
            2 => DVec3::NEG_Y,
            3 => DVec3::Z,
            _ => DVec3::new(0.0, half.z.into(), -f64::from(half.y)).normalize(),
        },
        Shape::CornerWedge { half } => match i {
            0 => DVec3::X,
            1 => DVec3::NEG_Y,
            2 => DVec3::NEG_Z,
            3 => DVec3::new(-f64::from(half.y), half.x.into(), 0.0).normalize(),
            _ => DVec3::new(0.0, half.z.into(), half.y.into()).normalize(),
        },
        Shape::Hull { hull, scale } | Shape::CookedHull { hull, scale } if scale.x == scale.y && scale.y == scale.z => hull.normals[i],
        Shape::Hull { hull, scale } | Shape::CookedHull { hull, scale } => {
            let s = scale.as_dvec3();
            (hull.normals[i] * DVec3::new(s.y * s.z, s.z * s.x, s.x * s.y)).normalize()
        }
        _ => unreachable!(),
    }
}

/// The box corner a box, wedge or corner wedge vertex index names.
fn corner(shape: &Shape, i: u32) -> u32 {
    match (shape, i) {
        (Shape::Wedge { .. }, 4) => 7,
        (Shape::Wedge { .. }, 5) => 6,
        (Shape::CornerWedge { .. }, 4) => 5,
        _ => i,
    }
}

/// All geometric arithmetic takes place relative to one body. A faraway world origin never enters a dot product.
#[derive(Clone, Copy)]
pub(super) struct Placed<'a> {
    pub shape: &'a Shape,
    pub rot: DMat3,
    pub center: DVec3,
    cylinder: (f64, f64),
    frame: &'a Frame,
}

impl<'a> Placed<'a> {
    pub fn new(shape: &'a Shape, frame: &'a Frame, pose: &Pose, origin: Vec3) -> Self {
        let cylinder = match shape {
            Shape::Cylinder { r, half_len } => (f64::from(*r), f64::from(*half_len)),
            _ => (0.0, 0.0),
        };
        Self { shape, rot: frame.rot, center: pose.pos.as_dvec3() - origin.as_dvec3(), frame, cylinder }
    }

    pub fn inset_cylinder(self, inset: f64) -> Self {
        Self { cylinder: ((self.cylinder.0 - inset).max(0.0), (self.cylinder.1 - inset).max(0.0)), ..self }
    }

    pub fn cylinder_dimensions(&self) -> (f64, f64) {
        self.cylinder
    }

    pub(super) fn physical_core(self) -> Self {
        match self.shape {
            Shape::Cylinder { .. } => self.inset_cylinder(f64::from(Shape::CONTACT_RIM)),
            Shape::CookedHull { hull, .. } if hull.vertices.len() <= 2 => {
                let start = self.vertex(0);
                let end = self.vertex(hull.vertices.len() as u32 - 1);
                let edge = end - start;
                let Some(x) = edge.try_normalize() else {
                    return Self { shape: &Shape::Ball { r: 0.0 }, center: start, ..self };
                };
                let y = x.any_orthonormal_vector();
                Self {
                    shape: &Shape::Cylinder { r: 0.0, half_len: 0.0 },
                    rot: DMat3::from_cols(x, y, x.cross(y)),
                    center: (start + end) * 0.5,
                    cylinder: (0.0, edge.length() * 0.5),
                    frame: self.frame,
                }
            }
            _ => self,
        }
    }

    pub fn radius(&self) -> f64 {
        match self.shape {
            Shape::Ball { r } => *r as f64,
            Shape::Cylinder { .. } => {
                let (r, h) = self.cylinder_dimensions();
                r.hypot(h)
            }
            Shape::Box { half } | Shape::Wedge { half } | Shape::CornerWedge { half } => half.as_dvec3().length(),
            Shape::Hull { hull, scale } | Shape::CookedHull { hull, scale } => (hull.bounds * scale.as_dvec3()).length(),
        }
    }

    pub fn count(&self) -> usize {
        match self.shape {
            Shape::Box { .. } => 8,
            Shape::Wedge { .. } => 6,
            Shape::CornerWedge { .. } => 5,
            Shape::Hull { hull, .. } | Shape::CookedHull { hull, .. } => hull.vertices.len(),
            _ => 0,
        }
    }

    pub fn local_vertex(&self, i: u32) -> DVec3 {
        let half = match self.shape {
            Shape::Box { half } | Shape::Wedge { half } | Shape::CornerWedge { half } => half.as_dvec3(),
            Shape::Hull { hull, scale } | Shape::CookedHull { hull, scale } => return hull.vertices[i as usize].as_dvec3() * scale.as_dvec3(),
            _ => unreachable!(),
        };
        let corner = corner(self.shape, i);
        let front = corner & 3;
        DVec3::new(
            if front == 1 || front == 2 { half.x } else { -half.x },
            if corner >= 4 { half.y } else { -half.y },
            if front >= 2 { half.z } else { -half.z },
        )
    }

    #[inline]
    pub fn vertex(&self, i: u32) -> DVec3 {
        match self.shape {
            Shape::Hull { hull, scale } | Shape::CookedHull { hull, scale } => self.center + self.rot * (hull.vertices[i as usize].as_dvec3() * scale.as_dvec3()),
            Shape::Box { .. } | Shape::Wedge { .. } | Shape::CornerWedge { .. } => {
                // `rot * local_vertex(i)` term by term, in glam's order: ((x * lx) + (y * ly)) + (z * lz).
                let corner = corner(self.shape, i);
                let front = corner & 3;
                let [x, y, z] = self.frame.axes;
                let x = if front == 1 || front == 2 { x } else { -x };
                let y = if corner >= 4 { y } else { -y };
                let z = if front >= 2 { z } else { -z };
                self.center + (x + y + z)
            }
            _ => self.center + self.rot * self.local_vertex(i),
        }
    }

    pub fn vertex_id(&self, i: u32) -> u32 {
        if matches!(self.shape, Shape::Box { .. }) {
            let v = self.local_vertex(i);
            let neg = v.cmplt(DVec3::ZERO).bitmask();
            ((!neg) & 7) | (neg << 3)
        } else {
            i
        }
    }

    pub fn edge_id(&self, i: u32, j: u32) -> u32 {
        if matches!(self.shape, Shape::Box { .. }) { self.vertex_id(i) & self.vertex_id(j) } else { edge(i, j) }
    }

    pub fn face_id(&self, i: usize) -> u32 {
        if matches!(self.shape, Shape::Box { .. }) { [1, 8, 2, 16, 4, 32][i] } else { face(i) }
    }

    pub fn faces(&self) -> usize {
        match self.shape {
            Shape::Box { .. } => 6,
            Shape::Wedge { .. } | Shape::CornerWedge { .. } => 5,
            Shape::Hull { hull, .. } | Shape::CookedHull { hull, .. } => hull.faces.len(),
            _ => 0,
        }
    }

    pub fn indices(&self, i: usize) -> &[u32] {
        match self.shape {
            Shape::Box { .. } => BOX_FACES[i],
            Shape::Wedge { .. } => WEDGE_FACES[i],
            Shape::CornerWedge { .. } => CORNER_FACES[i],
            Shape::Hull { hull, .. } | Shape::CookedHull { hull, .. } => &hull.faces[i],
            _ => unreachable!(),
        }
    }

    #[inline]
    pub fn normal(&self, i: usize) -> DVec3 {
        match self.shape {
            Shape::Hull { hull, scale } | Shape::CookedHull { hull, scale } if scale.x == scale.y && scale.y == scale.z => self.rot * hull.normals[i],
            Shape::Box { .. } | Shape::Wedge { .. } | Shape::CornerWedge { .. } if i < 6 => self.frame.normals[i],
            _ => self.rot * local_normal(self.shape, i),
        }
    }

    pub fn edges(&self) -> &[(u32, u32)] {
        match self.shape {
            Shape::Box { .. } => &BOX_EDGES,
            Shape::Wedge { .. } => &WEDGE_EDGES,
            Shape::CornerWedge { .. } => &CORNER_EDGES,
            Shape::Hull { hull, .. } | Shape::CookedHull { hull, .. } => &hull.edges,
            _ => &[],
        }
    }

    // Only the directions matter for the separating axis test. A box has twelve edges but only three directions.
    pub fn directions(&self, mut visit: impl FnMut(DVec3) -> bool) -> bool {
        let axes = self.rot;
        match self.shape {
            Shape::Box { .. } => visit(axes.x_axis) && visit(axes.y_axis) && visit(axes.z_axis),
            Shape::Wedge { half } => {
                visit(axes.x_axis) && visit(axes.y_axis) && visit(axes.z_axis) && visit(axes * DVec3::new(0.0, half.y.into(), half.z.into()).normalize())
            }
            Shape::CornerWedge { half } => {
                let h = half.as_dvec3();
                visit(axes.x_axis)
                    && visit(axes.y_axis)
                    && visit(axes.z_axis)
                    && visit(axes * DVec3::new(h.x, h.y, 0.0).normalize())
                    && visit(axes * DVec3::new(0.0, h.y, -h.z).normalize())
                    && visit(axes * DVec3::new(h.x, h.y, -h.z).normalize())
            }
            Shape::Hull { hull, scale } | Shape::CookedHull { hull, scale } => hull.directions.iter().all(|d| visit(axes * (*d * scale.as_dvec3()).normalize())),
            _ => unreachable!(),
        }
    }

    /// The two supporting plane heights, without transforming two support vertices back to world coordinates.
    pub fn interval(&self, n: DVec3) -> (f64, f64) {
        let d = self.rot.transpose() * n;
        let (low, high) = match self.shape {
            Shape::Box { half } => {
                let w = d.abs().dot(half.as_dvec3());
                (-w, w)
            }
            Shape::Wedge { half } => {
                let v = d * half.as_dvec3();
                let top = v.y + v.z;
                ((-v.y - v.z.abs()).min(top) - v.x.abs(), (-v.y + v.z.abs()).max(top) + v.x.abs())
            }
            Shape::CornerWedge { half } => {
                let v = d * half.as_dvec3();
                let top = v.x + v.y - v.z;
                let width = v.x.abs() + v.z.abs();
                ((-v.y - width).min(top), (-v.y + width).max(top))
            }
            Shape::Hull { hull, scale } | Shape::CookedHull { hull, scale } => {
                let d = d * scale.as_dvec3();
                let mut low = d.dot(hull.vertices[0].as_dvec3());
                let mut high = low;
                for &v in &hull.vertices[1..] {
                    let h = d.dot(v.as_dvec3());
                    low = low.min(h);
                    high = high.max(h);
                }
                (low, high)
            }
            _ => unreachable!(),
        };
        let center = n.dot(self.center);
        (center + low, center + high)
    }

    pub fn support(&self, dir: DVec3) -> DVec3 {
        let d = self.rot.transpose() * dir;
        let p = match self.shape {
            Shape::Ball { r } => d.normalize_or(DVec3::X) * f64::from(*r),
            Shape::Cylinder { .. } => {
                let (r, half_len) = self.cylinder_dimensions();
                let radial = DVec3::new(0.0, d.y, d.z);
                let tol = d.length() * 1e-15;
                let radial = if radial.length_squared() > tol * tol { radial.normalize() } else { DVec3::ZERO };
                DVec3::X
                    * if d.x > tol {
                        half_len
                    } else if d.x < -tol {
                        -half_len
                    } else {
                        0.0
                    }
                    + radial * r
            }
            Shape::Box { half } => d.signum() * half.as_dvec3(),
            Shape::Wedge { half } => {
                let h = half.as_dvec3();
                let mut p = DVec3::new(d.x.signum() * h.x, -h.y, d.z.signum() * h.z);
                if d.y * h.y + d.z * h.z > d.y * p.y + d.z * p.z {
                    p.y = h.y;
                    p.z = h.z;
                }
                p
            }
            Shape::CornerWedge { half } => {
                let h = half.as_dvec3();
                let bottom = DVec3::new(d.x.signum() * h.x, -h.y, d.z.signum() * h.z);
                let top = DVec3::new(h.x, h.y, -h.z);
                if d.dot(top) > d.dot(bottom) { top } else { bottom }
            }
            Shape::Hull { hull, scale } | Shape::CookedHull { hull, scale } => {
                let scale = scale.as_dvec3();
                let d = d * scale;
                let mut best = hull.vertices[0].as_dvec3();
                let mut value = d.dot(best);
                for q in &hull.vertices[1..] {
                    let q = q.as_dvec3();
                    let v = d.dot(q);
                    if v > value {
                        value = v;
                        best = q;
                    }
                }
                best * scale
            }
        };
        self.center + self.rot * p
    }

    pub fn best_face(&self, dir: DVec3) -> usize {
        (0..self.faces()).map(|i| (i,self.normal(i).dot(dir))).max_by(|a,b| a.1.total_cmp(&b.1)).unwrap().0
    }

    pub fn incident(&self, n: DVec3, eps: f64) -> usize {
        let height = self.support(n).dot(n);
        (0..self.faces())
            .filter(|&f| self.indices(f).iter().any(|&i| self.vertex(i).dot(n) >= height - eps))
            .map(|i| (i,self.normal(i).dot(n))).max_by(|a,b| a.1.total_cmp(&b.1)).unwrap().0
    }

    /// The signed distance, nearest boundary point, outward normal and feature of that point.
    pub fn nearest(&self, p: DVec3) -> (f64, DVec3, DVec3, u32) {
        let mut face_index = 0;
        let mut normal = DVec3::ZERO;
        let mut height = f64::NEG_INFINITY;
        for i in 0..self.faces() {
            let n = self.normal(i);
            let d = n.dot(p - self.vertex(self.indices(i)[0]));
            if d > height {
                height = d;
                normal = n;
                face_index = i;
            }
            if d >= 0.0 {
                let q = p - n * d;
                if self.on_face(i, q, n) {
                    return (d, q, n, self.face_id(i));
                }
            }
        }
        if height <= 0.0 && (self.faces() > 2 || self.on_face(face_index, p, normal)) {
            return (height, p - normal * height, normal, self.face_id(face_index));
        }
        let mut best = (f64::INFINITY, DVec3::ZERO, 0);
        for &(i, j) in self.edges() {
            let a = self.vertex(i);
            let b = self.vertex(j);
            let e = b - a;
            let t = ((p - a).dot(e) / e.length_squared()).clamp(0.0, 1.0);
            let q = a + t * e;
            let d = q.distance_squared(p);
            if d < best.0 {
                best = (
                    d,
                    q,
                    if t == 0.0 {
                        self.vertex_id(i)
                    } else if t == 1.0 {
                        self.vertex_id(j)
                    } else {
                        self.edge_id(i, j)
                    },
                );
            }
        }
        let d = best.0.sqrt();
        (d, best.1, (p - best.1).normalize_or(normal), best.2)
    }

    pub(super) fn on_face(&self, i: usize, p: DVec3, n: DVec3) -> bool {
        let indices = self.indices(i);
        (0..indices.len()).all(|j| {
            let a = self.vertex(indices[j]);
            let e = self.vertex(indices[(j + 1) % indices.len()]) - a;
            (e.cross(n)).dot(p - a) <= 0.0
        })
    }
}

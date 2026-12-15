//! Collision geometry and mass properties saved on TriangleMeshPart and its subclasses.
use std::cell::{OnceCell, RefCell};
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use glam::{Mat3, Vec3};
use rbx_dom_weak::types::Variant;
use rustc_hash::{FxHashMap, FxHasher};

use crate::{ClassId, Engine, InstanceId, NameId, Reflection, State};
use crate::project::Unmodeled;
use crate::world::{frame, physics::collide::{Hull, Pose, Shape}};

mod created;
pub(crate) mod query;
pub(crate) mod ray;
mod saved;
use created::{Created, Fidelity};
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::SHEET_HULL;

/// One convex piece in the original part coordinates. The bounds can lie outside Size / 2.
pub(crate) struct Piece {
    pub hull: Arc<Hull>,
    pub centre: Vec3,
    pub half: Vec3,
}

impl Piece {
    fn new(vertices: &[Vec3]) -> Option<Self> {
        let hull = Hull::from_points(vertices)?;
        let (min, max) = hull.vertices().iter().fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(min, max), &v| (min.min(v), max.max(v)));
        Some(Self { hull: Arc::new(hull), centre: (min + max) * 0.5, half: (max - min) * 0.5 })
    }

    fn sheet_contact_scale(&self, size: Vec3, original: Vec3, mut scale: Vec3) -> Vec3 {
        let thin = original.cmple(Vec3::splat(0.001)) & (self.half * 2.0).cmpgt(original);
        if thin.bitmask().count_ones() != 1 { return scale; }
        let axis = thin.bitmask().trailing_zeros() as usize;
        // The 6-by-3 Hull sheet at thicknesses 0.05, 0.5 and 5 supports a ball at Y 0, 60 and
        // 735. Its queried top is 7.5, 75 and 750. The contact core removes 0.1 before scaling.
        // A collapsed axis still needs an invertible normal transform. The smallest normal
        // float lets the solver use the same vertices and feature IDs at every thickness.
        let fraction = (size[axis] - 0.1).max(0.0) / size[axis].max(0.05);
        scale[axis] = (scale[axis] * fraction).max(f32::MIN_POSITIVE);
        scale
    }
}

#[derive(Clone, Copy)]
struct Moments {
    volume: f32,
    centre: Vec3,
    diag: Vec3,
    /// xy, xz, yz entries of the inertia about the centre, at unit density.
    cross: Vec3,
}

#[derive(Clone, Copy)]
enum Bounds {
    Part,
    Local { min: Vec3, max: Vec3 },
}

#[derive(Clone, Copy)]
struct Mass {
    moments: Moments,
    bounds: Option<Bounds>,
}

fn box_squares(size: Vec3) -> Vec3 {
    let sq = size * size;
    Vec3::new(sq.y + sq.z, sq.x + sq.z, sq.x + sq.y)
}

fn physical_box(size: Vec3) -> (f32, Mat3, Vec3) {
    let physical = size.max(Vec3::splat(0.05));
    let volume = physical.element_product();
    // At Size (4,6,8) the 0.747 box fallback gives diagonal (1600,1279.99988,831.99994).
    // This float and multiplication order reproduce all 288 diagonal readings, including capped volumes.
    (volume, Mat3::from_diagonal(box_squares(physical) * 0.08333333 * volume), Vec3::ZERO)
}

impl Mass {
    fn scaled(self, size: Vec3, scale: Vec3, density: f32, box_mass: bool) -> (f32, Mat3, Vec3) {
        // A tetrahedron saved with InitialSize (2,0,2) weighs 8 at Size (2,2,2) and
        // 0.2 at (2,0.001,2), while its collision surface remains the tetrahedron.
        let (volume, tensor, centre) = if box_mass {
            physical_box(size)
        } else {
            self.moments.scaled(scale)
        };
        let (min, max) = match self.bounds {
            Some(Bounds::Part) => (-size * 0.5, size * 0.5),
            Some(Bounds::Local { min, max }) => (min * scale, max * scale),
            None => return (volume * density, tensor * density, centre),
        };
        // The 0.747 sheet measurements give 0.018009 for a 6-by-3 plane and 0.036018 for its
        // 0.001-thick Box. The padding is in studs after scaling, including at a Size of five.
        let padding = Vec3::splat(0.001);
        let padded = max - min + padding;
        let limit = padded.element_product();
        // The 0.747 center-threshold sweep resolves the float32 rounding of the padded half-size:
        // the tolerated distance is 0.000999928 at half-size 4.166 and 0.001000047 at half-size 1.
        let middle = (min + max) * 0.5;
        let padded_half = (max - min) * 0.5 + padding;
        if centre.cmplt(middle - padded_half).any() || centre.cmpgt(middle + padded_half).any() {
            let inertia = Mat3::from_diagonal(box_squares(padded) * (limit / 12.0));
            return (volume.min(limit) * density, inertia * density, middle);
        }
        if volume > limit { (limit * density, tensor * (limit / volume) * density, centre) } else { (volume * density, tensor * density, centre) }
    }
}

impl Moments {
    fn saved(file: &Unmodeled) -> Option<Self> {
        let vector = |name| match file.plain(name) {
            Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
            _ => Vec3::NAN,
        };
        let volume = match file.plain("UnscaledVolume") {
            Some(Variant::Float32(v)) => *v,
            _ => f32::NAN,
        };
        let result = Self {
            volume,
            centre: vector("UnscaledCofm"),
            diag: vector("UnscaledVolInertiaDiags"),
            cross: vector("UnscaledVolInertiaOffDiags"),
        };
        // A class column can supply NaN for an absent field. When the entire record is absent
        // Studio takes the box. A partially populated record already reads NaN before parenting.
        let triples = [result.centre, result.diag, result.cross];
        if volume.is_nan() && triples.iter().all(|v| v.is_nan_mask().all()) {
            return None;
        }
        if !volume.is_finite() || triples.iter().any(|v| !v.is_finite()) {
            return Some(Self { volume: f32::NAN, centre: Vec3::NAN, diag: Vec3::NAN, cross: Vec3::NAN });
        }
        (volume > 0.0).then_some(result)
    }

    fn scaled(self, scale: Vec3) -> (f32, Mat3, Vec3) {
        // The diagonal of the centered second moment scales componentwise with squared length.
        // Studio takes the float32 half-trace before subtracting each diagonal. On the saved
        // 6-by-3 sheet the resulting Ixx is 57.174622 at a thickness scale of 50.
        let weight = scale.element_product();
        let q = (Vec3::splat(self.diag.element_sum() * 0.5) - self.diag) * scale * scale;
        let d = Vec3::new(q.y + q.z, q.x + q.z, q.x + q.y) * weight;
        let c = self.cross * Vec3::new(scale.x * scale.y, scale.x * scale.z, scale.y * scale.z) * weight;
        let inertia = Mat3::from_cols(Vec3::new(d.x, c.x, c.y), Vec3::new(c.x, d.y, c.z), Vec3::new(c.y, c.z, d.z));
        (self.volume * weight, inertia, self.centre * scale)
    }
}

fn stream(file: &Unmodeled) -> Option<&[u8]> {
    ["PhysicalConfigData", "PhysicsData"].into_iter().find_map(|name| file.bytes(name).filter(|b| !b.is_empty()))
}

#[derive(Default)]
struct Streams {
    // Every instance of an interned SharedString in a model plan borrows the same byte slice.
    by_address: FxHashMap<(usize, usize), Weak<Surface>>,
    by_content: FxHashMap<u64, Vec<Weak<Surface>>>,
}

type CreatedMeshes = RefCell<FxHashMap<(Rc<str>, Fidelity), Weak<Source>>>;

struct FileStream {
    data: Unmodeled,
    hash: u64,
    address: (usize, usize),
    pool: Weak<RefCell<Streams>>,
}

struct Surface {
    file: Option<FileStream>,
    bounds: OnceCell<Option<(Vec3, Vec3)>>,
    /// None is the stored BLOCK or an unreadable stream. An empty slice is a decoded empty surface.
    /// Wrapped in `RefCell<Option<_>>` so idle standby can shed decoded hulls from `Input::File`
    /// surfaces and decode them lazily again on demand.
    pieces: RefCell<Option<Option<Rc<[Piece]>>>>,
    /// The pieces' box tree for rays, made at the first ray that asks ([`ray_geometry`]; None: a few pieces)
    tree: RefCell<Option<Option<Rc<ray::PieceTree>>>>,
}

impl Drop for Surface {
    fn drop(&mut self) {
        let Some(file) = &self.file else { return };
        let Some(pool) = file.pool.upgrade() else { return };
        let mut map = pool.borrow_mut();
        map.by_address.remove(&file.address);
        if let Some(bucket) = map.by_content.get_mut(&file.hash) {
            bucket.retain(|entry| entry.strong_count() > 0);
            if bucket.is_empty() { map.by_content.remove(&file.hash); }
        }
    }
}

struct Source {
    input: Input,
    mass: OnceCell<Option<Mass>>,
    surface: OnceCell<Option<Rc<Surface>>>,
}

enum Input {
    Empty,
    File { data: Unmodeled, streams: Rc<RefCell<Streams>> },
    Created { shape: Created, key: (Rc<str>, Fidelity), pool: Weak<CreatedMeshes> },
}

/// Immutable part geometry carried by a loopback copy. Both engines can borrow the same hulls.
#[derive(Clone)]
pub struct Binding(Rc<Source>);

pub(crate) fn binding(state: &State, part: InstanceId) -> Option<Binding> {
    let meshes = state.mesh_collision.as_ref()?;
    meshes.source(state, part).map(Binding)
}

/// A [`Binding`] another thread can own (loopback/sendable.rs): the geometry's input, which the receiving engine makes a source of
/// again, its stream interned with its own, a created mesh pooled with its own by the same key
#[derive(Clone, Debug)]
pub(crate) enum SentBinding {
    Empty,
    File(Unmodeled),
    Created { key: (Arc<str>, Fidelity), parts: created::CreatedParts },
}

impl Binding {
    pub(crate) fn sent(&self) -> SentBinding {
        match &self.0.input {
            Input::Empty => SentBinding::Empty,
            Input::File { data, .. } => SentBinding::File(data.clone()),
            Input::Created { shape, key, .. } => SentBinding::Created { key: (Arc::from(&*key.0), key.1), parts: shape.parts() },
        }
    }
}

/// [`SentBinding`] made a binding of the engine of `state` again: the same input, its decoded geometry that engine's own
pub(crate) fn received(state: Option<&State>, sent: &SentBinding) -> Binding {
    let meshes = state.and_then(|state| state.mesh_collision.as_deref());
    Binding(match sent {
        SentBinding::Empty => match meshes {
            Some(meshes) => meshes.empty.get_or_init(|| Source::new(Input::Empty)).clone(),
            None => Source::new(Input::Empty),
        },
        SentBinding::File(data) => {
            let streams = meshes.map_or_else(Rc::default, |meshes| meshes.surfaces.get_or_init(Rc::default).clone());
            Source::new(Input::File { data: data.clone(), streams })
        }
        SentBinding::Created { key, parts } => {
            let key = (Rc::<str>::from(&*key.0), key.1);
            let Some(meshes) = meshes else {
                return Binding(Source::new(Input::Created { shape: Created::of_parts(parts), key, pool: Weak::new() }));
            };
            let pool = meshes.created.get_or_init(Rc::default);
            let mut created = pool.borrow_mut();
            let slot = created.entry(key.clone()).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let source = Source::new(Input::Created { shape: Created::of_parts(parts), key, pool: Rc::downgrade(pool) });
                *slot = Rc::downgrade(&source);
                source
            })
        }
    })
}

pub(crate) fn cached(state: &State, part: InstanceId) -> Option<Binding> {
    state.mesh_collision.as_ref()?.parts.borrow().get(part.index as usize)?.clone().map(Binding)
}

pub(crate) fn receive(state: &mut State, part: InstanceId, source: Binding) {
    if let Some(meshes) = &state.mesh_collision {
        meshes.put(part, source.0);
        changed(state, part);
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        if let Input::Created { key, pool, .. } = &self.input && let Some(pool) = pool.upgrade() {
            pool.borrow_mut().remove(key);
        }
    }
}

impl Source {
    fn new(input: Input) -> Rc<Self> {
        Rc::new(Self { input, mass: OnceCell::new(), surface: OnceCell::new() })
    }

    fn surface(&self) -> Option<&Rc<Surface>> {
        self.surface.get_or_init(|| match &self.input {
            Input::Empty => None,
            Input::File { data, streams } => Streams::surface(streams, data),
            Input::Created { .. } => Some(Rc::new(Surface { file: None, bounds: OnceCell::new(), pieces: RefCell::new(None),
                tree: RefCell::new(None),
            })),
        }).as_ref()
    }

    fn collision_bounds(&self) -> Option<Bounds> {
        match &self.input {
            Input::Empty => None,
            Input::Created { shape, .. } => shape.collision_bounds(),
            Input::File { data, .. } => {
                let bytes = stream(data)?;
                if saved::fidelity(bytes) == Some("Box") { return Some(Bounds::Part); }
                self.surface()?.bounds.get_or_init(|| saved::bounds(bytes)).map(|(min, max)| Bounds::Local { min, max })
            }
        }
    }
}

/// Only engines with mesh physics enabled install this cache. A size change reuses the same pieces.
pub(crate) struct Meshes {
    reflection: Arc<Reflection>,
    triangle_mesh: ClassId,
    initial_size: NameId,
    /// Arena slots are cleared before reuse. No map lookup is needed on a part's mass or collider read.
    parts: RefCell<Vec<Option<Rc<Source>>>>,
    empty: OnceCell<Rc<Source>>,
    /// Streams have an internal fidelity byte. Equal bytes across imported plans share one hull set.
    /// Weak entries let the last clone release its source plan and decoded geometry.
    surfaces: OnceCell<Rc<RefCell<Streams>>>,
    created: OnceCell<Rc<CreatedMeshes>>,
}

pub(crate) fn install(engine: &Engine) {
    let reflection = &engine.reflection;
    let (Some(class), Some(initial_size)) = (reflection.class_id("TriangleMeshPart"), reflection.name_id("InitialSize")) else { return };
    engine.state.borrow_mut().mesh_collision = Some(Box::new(Meshes {
        reflection: reflection.clone(), triangle_mesh: class, initial_size,
        parts: Default::default(), empty: OnceCell::new(), surfaces: Default::default(), created: Default::default(),
    }));
    engine.hooks.borrow_mut().instance_freed.push(Box::new(|state, id| {
        if let Some(meshes) = &state.mesh_collision && let Some(slot) = meshes.parts.borrow_mut().get_mut(id.index as usize) {
            *slot = None;
        }
    }));
}

impl Meshes {
    fn put(&self, part: InstanceId, source: Rc<Source>) {
        let mut parts = self.parts.borrow_mut();
        let index = part.index as usize;
        if parts.len() <= index { parts.resize_with(index + 1, || None); }
        parts[index] = Some(source);
    }

    fn is_mesh(&self, state: &State, part: InstanceId) -> bool {
        self.reflection.class(state.dom.at(part).class).is_a(self.triangle_mesh)
    }

    fn source(&self, state: &State, part: InstanceId) -> Option<Rc<Source>> {
        if !self.is_mesh(state, part) { return None; }
        let object = state.dom.at(part);
        if let Some(Some(source)) = self.parts.borrow().get(part.index as usize) { return Some(source.clone()); }
        let Some(file) = object.cold().unmodeled.as_ref() else {
            return Some(self.empty.get_or_init(|| Source::new(Input::Empty)).clone());
        };
        // A loopback client can be the first to query a replicated part. Its source must still
        // intern the stream alongside other parts from the same server plan.
        let streams = self.surfaces.get_or_init(Rc::default).clone();
        let source = Source::new(Input::File { data: file.clone(), streams });
        self.put(part, source.clone());
        Some(source)
    }

    fn dimensions(&self, state: &State, part: InstanceId, source: &Source, size: Vec3) -> Option<(Vec3, Vec3)> {
        if !size.is_finite() { return None; }
        let original = state.dom.raw_get(part, self.initial_size).and_then(frame::vector_of)?;
        // A 0.001-high sheet's stored Hull has top Y 0.15 and a playing 0.747 ray hits Y 7.5.
        // With only Y zero in the file, the tetrahedron's ray doubles in height (1.1 to 2.2).
        // With all axes zero the Hull sheet hits Y 0.025: its saved bounds are 12 by 0.3 by 6.
        let basis = if original == Vec3::ZERO {
            match source.collision_bounds() {
                Some(Bounds::Local { min, max }) => max - min,
                _ => Vec3::ONE,
            }
        } else { original };
        let divisor = Vec3::select(basis.cmpeq(Vec3::ZERO), Vec3::ONE, basis);
        let scale = size.max(Vec3::splat(0.05)) / divisor;
        (scale.is_finite() && scale.min_element() > 0.0).then_some((original, scale))
    }

    /// Drops decoded convex hulls and ray piece trees cached on file-backed [`Surface`]s so an idle
    /// standby process returns them to the OS. Active physics colliders keep their own `Arc<Hull>`s;
    /// any later query or lazy collider expansion decodes the surface identically from its `FileStream`.
    pub(crate) fn shed_decoded(&self) {
        let Some(streams) = self.surfaces.get() else { return };
        let pool = streams.borrow();
        let clear = |weak: &Weak<Surface>| {
            if let Some(surface) = weak.upgrade()
                && surface.file.is_some()
            {
                *surface.pieces.borrow_mut() = None;
                *surface.tree.borrow_mut() = None;
            }
        };
        for weak in pool.by_address.values() {
            clear(weak);
        }
        for bucket in pool.by_content.values() {
            for weak in bucket {
                clear(weak);
            }
        }
    }
}

impl Streams {
    fn surface(surfaces: &Rc<RefCell<Self>>, file: &Unmodeled) -> Option<Rc<Surface>> {
        let bytes = stream(file)?;
        let mut pool = surfaces.borrow_mut();
        let address = (bytes.as_ptr() as usize, bytes.len());
        if let Some(surface) = pool.by_address.get(&address).and_then(Weak::upgrade) { return Some(surface); }
        let mut hash = FxHasher::default();
        bytes.hash(&mut hash);
        let hash = hash.finish();
        let bucket = pool.by_content.entry(hash).or_default();
        if let Some(found) = bucket.iter().filter_map(Weak::upgrade).find(|candidate| candidate.file.as_ref().and_then(|f| stream(&f.data)) == Some(bytes)) {
            return Some(found);
        }
        let surface = Rc::new(Surface { file: Some(FileStream { data: file.clone(), hash, address, pool: Rc::downgrade(surfaces) }),
            bounds: OnceCell::new(), pieces: RefCell::new(None),
            tree: RefCell::new(None),
        });
        bucket.push(Rc::downgrade(&surface));
        // Only index bytes pinned by this surface itself. A separate import with the same contents
        // can release its source plan while this one is still alive.
        pool.by_address.insert(address, Rc::downgrade(&surface));
        Some(surface)
    }
}

/// Scaled local mass, centered inertia and center. The caller supplies the material's density.
pub(crate) fn mass(state: &State, part: InstanceId, size: Vec3, density: f32) -> Option<(f32, Mat3, Vec3)> {
    let meshes = state.mesh_collision.as_ref()?;
    let source = meshes.source(state, part)?;
    let mass = *source.mass.get_or_init(|| {
        let moments = match &source.input {
            Input::Empty => None,
            Input::File { data, .. } => Moments::saved(data),
            Input::Created { shape, .. } => shape.moments(),
        }?;
        Some(Mass { moments, bounds: source.collision_bounds() })
    });
    let Some(mass) = mass else {
        let (volume, tensor, centre) = physical_box(size);
        return Some((volume * density, tensor * density, centre));
    };
    let (original, scale) = meshes.dimensions(state, part, &source, size)?;
    Some(mass.scaled(size, scale, density, original.cmpeq(Vec3::ZERO).any()))
}

/// The saved bounds can extend many grid cells past the part's nominal box.
pub(crate) fn query_bounds(state: &State, part: InstanceId, size: Vec3) -> Option<(Vec3, Vec3)> {
    local_bounds(state, part, size, false)
}

pub(crate) fn local_bounds(state: &State, part: InstanceId, size: Vec3, cooked: bool) -> Option<(Vec3, Vec3)> {
    let meshes = state.mesh_collision.as_ref()?;
    let source = meshes.source(state, part)?;
    let bounds = if cooked && matches!(&source.input, Input::Empty) { Bounds::Part } else { source.collision_bounds()? };
    match bounds {
        Bounds::Part => Some((Vec3::ZERO, size.max(Vec3::splat(0.05)))),
        Bounds::Local { min, max } => {
            let (_, scale) = meshes.dimensions(state, part, &source, size)?;
            let centre = (min * 0.5 + max * 0.5) * scale;
            let extent = (max - min) * scale;
            let extent = if cooked { extent * core_fraction(size) + Vec3::splat(2.0 * Shape::CONTACT_RIM) } else { extent };
            (centre.is_finite() && extent.is_finite()).then_some((centre, extent))
        }
    }
}

/// The spatial index reads a mesh's stored header on its first filing. Until a mesh has
/// appeared, a world of primitive parts can keep its existing cast for the whole traversal.
pub(crate) fn has_indexed_meshes(state: &State) -> bool {
    state.mesh_collision.as_ref().is_some_and(|meshes| meshes.empty.get().is_some() || !meshes.parts.borrow().is_empty())
}

pub(crate) fn has_hull_bounds(state: &State, part: InstanceId) -> bool {
    state.mesh_collision.as_ref().and_then(|meshes| meshes.source(state, part))
        .and_then(|source| source.collision_bounds()).is_some_and(|bounds| matches!(bounds, Bounds::Local { .. }))
}

/// Conservative part-local `(centre, half)` for deferring convex hull decoding of an anchored
/// MeshPart/Union until its first broadphase overlap. Returns `None` for non-meshes, Box-fidelity
/// meshes, empty sources, or legacy thin sheets whose contact scale expands past saved bounds.
pub(crate) fn deferred_bounds(state: &State, part: InstanceId, size: Vec3, next_generation: bool) -> Option<(Vec3, Vec3)> {
    let meshes = state.mesh_collision.as_ref()?;
    let source = meshes.source(state, part)?;
    let Bounds::Local { min, max } = source.collision_bounds()? else { return None };
    let (original, scale) = meshes.dimensions(state, part, &source, size)?;
    if !next_generation && original.min_element() <= 0.001 && fidelity_name(state, part) == Some("Hull") {
        return None;
    }
    let centre = (min * 0.5 + max * 0.5) * scale;
    let extent = (max - min) * scale;
    let extent = if next_generation {
        extent * core_fraction(size) + Vec3::splat(2.0 * Shape::CONTACT_RIM)
    } else {
        extent
    };
    if !centre.is_finite() || !extent.is_finite() {
        return None;
    }
    // Enclose both the scaled hull bounds (+ small rounding pad) and the nominal fallback box so
    // any candidate pair that could overlap an expanded hull or fallback box overlaps this box first.
    let pad = Vec3::splat(0.01);
    let hull_lo = centre - extent * 0.5 - pad;
    let hull_hi = centre + extent * 0.5 + pad;
    let box_h = box_half(state, part, size * 0.5).max(Vec3::splat(0.025));
    let lo = hull_lo.min(-box_h);
    let hi = hull_hi.max(box_h);
    Some(((lo + hi) * 0.5, (hi - lo) * 0.5))
}

pub(crate) fn geometry(state: &State, part: InstanceId, size: Vec3) -> Option<(Rc<[Piece]>, Vec3)> {
    let (_, pieces, scale) = surface_geometry(state, part, size)?;
    Some((pieces, scale))
}

/// A part's pieces, their box tree for rays and the scale ([`ray_geometry`])
type RayGeometry = (Rc<[Piece]>, Option<Rc<ray::PieceTree>>, Vec3);

/// [`geometry`] with its pieces' box tree for rays ([`ray::PieceTree`]: made at the first ray that asks and kept with the
/// surface; None for a few pieces)
fn ray_geometry(state: &State, part: InstanceId, size: Vec3) -> Option<RayGeometry> {
    let (surface, pieces, scale) = surface_geometry(state, part, size)?;
    let tree = if let Some(cached) = surface.tree.borrow().as_ref() {
        cached.clone()
    } else {
        let built = ray::PieceTree::new(&pieces).map(Rc::new);
        *surface.tree.borrow_mut() = Some(built.clone());
        built
    };
    Some((pieces, tree, scale))
}

/// [`geometry`] and the surface holding its pieces
fn surface_geometry(state: &State, part: InstanceId, size: Vec3) -> Option<(Rc<Surface>, Rc<[Piece]>, Vec3)> {
    let meshes = state.mesh_collision.as_ref()?;
    let source = meshes.source(state, part)?;
    let (_, scale) = meshes.dimensions(state, part, &source, size)?;
    let surface = source.surface()?;
    let pieces = if let Some(cached) = surface.pieces.borrow().as_ref() {
        cached.clone()
    } else {
        let decoded = match &source.input {
            Input::File { data: file, .. } => match saved::decode(stream(file)?)? {
                saved::Geometry::Pieces(groups) => Some(groups.iter().filter_map(|v| Piece::new(v)).collect()),
                saved::Geometry::Box => None,
            },
            Input::Created { shape, .. } => shape.pieces(),
            Input::Empty => None,
        };
        *surface.pieces.borrow_mut() = Some(decoded.clone());
        decoded
    };
    Some((surface.clone(), pieces?, scale))
}

fn core_fraction(size: Vec3) -> Vec3 {
    let rim = Vec3::splat(Shape::CONTACT_RIM);
    (size - rim * 2.0).max(Vec3::ZERO) / size.max(rim)
}

fn cooked_colliders(pieces: &[Piece], size: Vec3, scale: Vec3, mut emit: impl FnMut(Shape, Pose, Vec3, Vec3)) {
    // On the 0.749 inclined tetrahedron and sheet, the first correction used a .05-stud rim.
    // The disjoint union shrinks about the bounds of all its pieces taken together.
    let Some((lo, hi)) = pieces.iter().map(|p| (p.centre - p.half, p.centre + p.half))
        .reduce(|(lo, hi), (min, max)| (lo.min(min), hi.max(max))) else { return };
    let rim = Vec3::splat(Shape::CONTACT_RIM);
    let fraction = core_fraction(size);
    let core_scale = scale * fraction;
    let pos = (lo * 0.5 + hi * 0.5) * (scale * (Vec3::ONE - fraction));
    if !pos.is_finite() { return; }
    let local = Pose { pos, ..Pose::IDENTITY };
    for piece in pieces {
        let centre = piece.centre * core_scale;
        let half = piece.half * core_scale + rim;
        if centre.is_finite() && half.is_finite()
            && let Some(shape) = Shape::cooked_hull(piece.hull.clone(), core_scale) {
            emit(shape, local, centre, half);
        }
    }
}

pub(crate) fn colliders(state: &State, part: InstanceId, size: Vec3, next_generation: bool, mut emit: impl FnMut(Shape, Pose, Vec3, Vec3)) -> bool {
    let Some((pieces, mut scale)) = geometry(state, part, size) else { return false; };
    if next_generation {
        cooked_colliders(&pieces, size, scale, emit);
        return true;
    }
    if let [piece] = &*pieces
        && let Some(meshes) = &state.mesh_collision
        && let Some(original) = state.dom.raw_get(part, meshes.initial_size).and_then(frame::vector_of)
        && original.min_element() <= 0.001 && fidelity_name(state, part) == Some("Hull") {
        scale = piece.sheet_contact_scale(size, original, scale);
    }
    for piece in pieces.iter() {
        emit(Shape::Hull { hull: piece.hull.clone(), scale }, Pose::IDENTITY, piece.centre * scale, piece.half * scale);
    }
    true
}

/// A playing Box sheet 0.001 studs high is hit at Y 0.025 on both sides of the part.
pub(crate) fn box_half(state: &State, part: InstanceId, half: Vec3) -> Vec3 {
    if half.min_element() < 0.025 && fidelity_name(state, part) == Some("Box") {
        half.max(Vec3::splat(0.025))
    } else {
        half
    }
}

pub(crate) fn fidelity_name(state: &State, part: InstanceId) -> Option<&'static str> {
    let meshes = state.mesh_collision.as_ref()?;
    match &meshes.source(state, part)?.input {
        Input::Empty => Some("Box"),
        Input::File { data, .. } => saved::fidelity(stream(data)?),
        Input::Created { shape, .. } => Some(shape.fidelity_name()),
    }
}

pub(crate) fn created(engine: &Engine, state: &State, part: InstanceId, key: &str, mesh: &crate::meshes::Mesh, fidelity: NameId) {
    let Some(meshes) = &state.mesh_collision else { return };
    let name = state.dom.at(part).props().get(fidelity).and_then(crate::value::Value::as_enum)
        .map(|item| engine.reflection.enum_item_info(item).name.as_ref());
    let fidelity = match name {
        Some("Box") => Fidelity::Box,
        Some("Hull") => Fidelity::Hull,
        Some("PreciseConvexDecomposition") => Fidelity::Precise,
        _ => Fidelity::Default,
    };
    let key = (Rc::<str>::from(key), fidelity);
    let source = {
        let pool = meshes.created.get_or_init(Rc::default);
        let mut created = pool.borrow_mut();
        let slot = created.entry(key.clone()).or_default();
        slot.upgrade().unwrap_or_else(|| {
            let source = Source::new(Input::Created { shape: Created::new(mesh.collision_triangles(), fidelity),
                key, pool: Rc::downgrade(pool) });
            *slot = Rc::downgrade(&source);
            source
        })
    };
    meshes.put(part, source);
}

pub(crate) fn apply(state: &mut State, source: InstanceId, target: InstanceId) {
    if let Some(meshes) = &state.mesh_collision {
        let source = meshes.source(state, source).unwrap_or_else(|| meshes.empty.get_or_init(|| Source::new(Input::Empty)).clone());
        meshes.put(target, source);
        changed(state, target);
        if let Some(log) = &mut state.loopback_log { log.push(crate::loopback::replicate::Change::Mesh(target)); }
    }
}

pub(crate) fn loaded(state: &mut State, target: InstanceId, incoming: &Unmodeled) {
    if let Some(meshes) = &state.mesh_collision && meshes.reflection.class(state.dom.at(target).class).is_a(meshes.triangle_mesh)
        && (["PhysicsData", "PhysicalConfigData"].iter().any(|key| incoming.bytes(key).is_some())
            || ["UnscaledVolume", "UnscaledCofm", "UnscaledVolInertiaDiags", "UnscaledVolInertiaOffDiags"]
                .iter().any(|key| incoming.plain(key).is_some())) {
        if let Some(slot) = meshes.parts.borrow_mut().get_mut(target.index as usize) { *slot = None; }
        changed(state, target);
    }
}

fn changed(state: &mut State, target: InstanceId) {
    crate::world::broadphase::mesh_bounds_changed(state, target);
    crate::world::joints::mass_changed(state, target);
    if let Some(physics) = &mut state.physics { physics.geometry_changed(); }
}

pub(crate) fn cloned(state: &State, pairs: &[(InstanceId, InstanceId)]) {
    if let Some(meshes) = &state.mesh_collision {
        if meshes.parts.borrow().is_empty() { return; }
        for &(from, to) in pairs {
            let source = meshes.parts.borrow().get(from.index as usize).and_then(Clone::clone);
            if let Some(source) = source { meshes.put(to, source); }
        }
    }
}

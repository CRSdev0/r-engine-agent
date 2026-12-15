use glam::Vec3;
use super::{body::Bodies, broad::Pair, collide::{BoxEdge, Manifold, Pose, Shape, WitnessPatch, collide_rounded_with}, solver::{MARGIN, SLOP}};

#[derive(Clone, Copy)]
pub(super) struct Material {
    wf: f32,
    we: f32,
    fw: f32,
    ew: f32,
}
impl Material {
    pub fn from_properties(p: [f32; 6]) -> Self {
        let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
        let (f, e, fw, ew) = (finite(p[1]), finite(p[2]), finite(p[3]), finite(p[4]));
        Self { wf: fw * f, we: ew * e, fw, ew }
    }

    #[inline(always)]
    pub fn combine(self, b: Self) -> (f32, f32) {
        // Studio 0.747 material grid: 150 coefficient/weight pairs, including two zero weights.
        let fw = self.fw + b.fw;
        let ew = self.ew + b.ew;
        (
            if fw > 0.0 { (self.wf + b.wf) / fw } else { 0.0 },
            if ew > 0.0 { (self.we + b.we) / ew } else { 0.0 },
        )
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Impulse {
    pub feature: u32,
    pub normal: f32,
    pub tangent: Vec3,
    /// NextGen: the friction force's components in the point's own basis (t1, t2) on its last step, which Studio
    /// carries as they are into the next step's basis (`tangent` is the same force in world space).
    pub basis: [f32; 2],
    /// NextGen: the point's start-of-step slip speed on its last step, 0 when new (the rolling allowance's gate).
    pub slip: f32,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Cache {
    pub normal: Vec3,
    pub points: [Impulse; 4],
    anchors: [[Vec3; 2]; 4],
    nextgen_edge: BoxEdge,
    nextgen_witness: WitnessPatch,
    pub len: usize,
    /// NextGen has tested this pair before (a pair new to the pair list is not): a box pair overlapping at its first test
    /// with an end in its first frame is admitted at once (nextgen/mod.rs `box_admission`).
    pub seen: bool,
}

impl Cache {
    pub fn nextgen_manifold(&mut self, a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, out: &mut Manifold) -> bool {
        self.nextgen_manifold_with(a, pa, b, pb, MARGIN, out)
    }

    /// `nextgen_manifold` at a given margin (a held contact's `HELD_MARGIN`).
    pub fn nextgen_manifold_with(&mut self, a: &Shape, pa: &Pose, b: &Shape, pb: &Pose, margin: f32, out: &mut Manifold) -> bool {
        if !collide_rounded_with(a, pa, b, pb, margin, self.len > 0, out) {
            self.nextgen_edge = Default::default();
            self.nextgen_witness = Default::default();
            return false;
        }
        self.nextgen_edge.refresh(a, pa, b, pb, SLOP, out);
        self.nextgen_witness.update(a, pa, b, pb, margin, out);
        true
    }

    /// The deepest point's overlap at these shape poses, from the last refresh's anchors.
    pub fn depth_at(&self, a: &Pose, b: &Pose) -> f32 {
        self.anchors[..self.len].iter()
            .map(|[on_a, on_b]| self.normal.dot((a.pos + a.rot * *on_a) - (b.pos + b.rot * *on_b)))
            .fold(f32::NEG_INFINITY, f32::max)
    }

    pub fn refresh(&mut self, manifold: &Manifold, a: &Pose, b: &Pose, slop: f32) {
        let points = &manifold.points[..manifold.len as usize];
        let (ra, rb) = (a.rot.transpose(), b.rot.transpose());
        let mut anchors = [[Vec3::ZERO; 2]; 4];
        for (pair, p) in anchors.iter_mut().zip(points) {
            let half_depth = manifold.normal * (0.5 * p.depth);
            // The narrowphase gives the midpoint between the two surface witnesses.
            *pair = [ra * ((p.pos - a.pos) + half_depth), rb * ((p.pos - b.pos) - half_depth)];
        }
        let compatible = self.len != 0 && self.normal.dot(manifold.normal) >= 0.9;
        let ordered = compatible && self.len == points.len() && points.iter().zip(&self.points).all(|(p, prior)| p.id == prior.feature);
        if !ordered {
            let old = self.points;
            let mut used = [false; 4];
            let mut matched = [false; 4];
            for (i, p) in points.iter().enumerate() {
                self.points[i] = Impulse { feature: p.id, ..Default::default() };
                if compatible && let Some(j) = (0..self.len).find(|&j| !used[j] && old[j].feature == p.id) {
                    self.points[i] = old[j];
                    used[j] = true;
                    matched[i] = true;
                }
            }
            if compatible && matched[..points.len()].contains(&false) && used[..self.len].contains(&false) {
                // A flush edge can change feature classification under a tiny rotation. Limit fallback
                // to the overlap slop and a quarter of the closest corner spacing, on both surfaces.
                let mut radius2 = slop * slop;
                for (i, p) in points.iter().enumerate() {
                    for other in &points[..i] { radius2 = radius2.min(p.pos.distance_squared(other.pos) * 0.0625); }
                }
                loop {
                    let mut nearest = None;
                    let mut best = radius2;
                    for (i, now) in anchors[..points.len()].iter().enumerate().filter(|(i, _)| !matched[*i]) {
                        for (j, prior) in self.anchors[..self.len].iter().enumerate().filter(|(j, _)| !used[*j]) {
                            let distance = now[0].distance_squared(prior[0]).max(now[1].distance_squared(prior[1]));
                            if distance <= radius2 && (nearest.is_none() || distance < best) { nearest = Some((i, j)); best = distance; }
                        }
                    }
                    let Some((i, j)) = nearest else { break };
                    self.points[i] = Impulse { feature: points[i].id, ..old[j] };
                    used[j] = true;
                    matched[i] = true;
                }
            }
        }
        self.anchors = anchors;
        self.normal = manifold.normal;
        self.len = points.len();
    }
}

#[derive(Default)]
pub(super) struct Contacts {
    pub current: Vec<(Pair, Cache)>,
    pub retained: Vec<RetainedSupport>,
    /// Bodies a pose write found asleep, until NextGen steps them: their contacts start within its held margin.
    pub held: Vec<super::body::BodyId>,
    previous: Vec<(Pair, Cache)>,
    invalid: Vec<bool>,
    touched: Vec<usize>,
}

pub(super) struct RetainedSupport {
    pub pair: Pair,
    pub fixed: usize,
    pub parts: [crate::InstanceId; 2],
    pub old_pose: Pose,
    pub old_centre: Vec3,
    pub used: bool,
    /// The `fixed` end is a sleeping load moved by a pose write ([`super::broad::Broad::remember_moved_load`]), not an
    /// anchored support. Its old pose places the contact, and the load's new centre takes the lever arms.
    pub moved: bool,
}

impl Contacts {
    pub fn pairs(&mut self, pairs: &[Pair]) {
        if pairs.len() == self.current.len() && pairs.iter().zip(&self.current).all(|(p, (c, _))| *p == *c) {
            return;
        }
        std::mem::swap(&mut self.current, &mut self.previous);
        self.current.clear();
        self.current.reserve(pairs.len());
        let mut i = 0;
        let prev_len = self.previous.len();
        for &pair in pairs {
            while i < prev_len && self.previous[i].0 < pair { i += 1; }
            let cache = if i < prev_len && self.previous[i].0 == pair {
                self.previous[i].1
            } else {
                Cache::default()
            };
            self.current.push((pair, cache));
        }
    }

    /// Drops the contacts of bodies whose pose was written this frame. NextGen keeps those of a body that was asleep when
    /// written: Studio 0.749 (measure-contact/lift-margin5) holds a sleeping block set up to 3.5e-6 off its floor on its
    /// rows, where the same lift made while it is awake falls a 240 Hz tick before the contact returns.
    pub fn discard_reframed(&mut self, bodies: &Bodies) {
        let dropped = |shape: usize| { let meta = &bodies.meta[bodies.shapes[shape].body]; meta.reframe && !meta.moved_asleep };
        self.current.retain(|(pair, _)| !dropped(pair.0) && !dropped(pair.1));
        self.previous.clear();
    }

    pub fn invalidate(&mut self, shapes: std::ops::Range<usize>) {
        self.retained.retain(|entry| !shapes.contains(&entry.pair.0) && !shapes.contains(&entry.pair.1));
        if shapes.is_empty() || self.current.is_empty() { return; }
        if self.invalid.len() < shapes.end { self.invalid.resize(shapes.end, false); }
        for i in shapes {
            if !self.invalid[i] { self.invalid[i] = true; self.touched.push(i); }
        }
    }

    pub fn finish_edits(&mut self) {
        if self.touched.is_empty() { return; }
        let removed = |i| self.invalid.get(i).copied().unwrap_or(false);
        self.current.retain(|(pair, _)| !removed(pair.0) && !removed(pair.1));
        for i in self.touched.drain(..) { self.invalid[i] = false; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rigid_physics_warm_starts_reidentified_corners_only_once_on_both_surfaces() {
        use super::super::collide::ContactPoint;
        let patch = |ids: [u32; 4], xs: [f32; 4], shift: Vec3| Manifold {
            normal: Vec3::Y, len: 4, points: std::array::from_fn(|i| ContactPoint { id: ids[i], depth: 0.01, pos: shift + Vec3::X * xs[i] }),
        };
        let mut cache = Cache::default();
        let initial = patch([1, 2, 3, 4], [0.0, 1.0, 2.0, 3.0], Vec3::ZERO);
        cache.refresh(&initial, &Pose::IDENTITY, &Pose::IDENTITY, 0.05);
        for (i, p) in cache.points.iter_mut().enumerate() {
            p.normal = i as f32 + 1.0;
            p.tangent = Vec3::Z * p.normal;
        }
        let shift = Vec3::new(72.0, 11.0, 50.0);
        let pose = Pose { pos: shift, ..Pose::IDENTITY };
        let changed = patch([33, 2, 44, 11], [2.00001, 1.00001, 3.00001, 0.00001], shift);
        cache.refresh(&changed, &pose, &pose, 0.05);
        assert_eq!(cache.points.map(|p| p.normal), [3.0, 2.0, 4.0, 1.0]);
        assert_eq!(cache.points.map(|p| p.tangent.z), [3.0, 2.0, 4.0, 1.0]);
        let mut crowded = patch([100, 11, 33, 200], [0.0, 0.001, 2.0, 5.0], shift);
        cache.refresh(&crowded, &pose, &pose, 0.05);
        assert_eq!(cache.points.map(|p| p.normal), [0.0, 1.0, 3.0, 0.0]);
        crowded.points[1].id = 111;
        let other = Pose { pos: shift + Vec3::X * 0.2, ..Pose::IDENTITY };
        cache.refresh(&crowded, &pose, &other, 0.05);
        assert_eq!(cache.points[1].normal, 0.0);
        crowded.normal = Vec3::X;
        cache.refresh(&crowded, &pose, &other, 0.05);
        assert_eq!(cache.points.map(|p| p.normal), [0.0; 4]);
    }

    #[test]
    fn rigid_physics_materials_use_their_own_friction_and_elasticity_weights() {
        let a = Material::from_properties([1.0, 0.25, 0.0, 1.0, 3.0, 0.0]);
        let b = Material::from_properties([1.0, 0.75, 1.0, 3.0, 1.0, 0.0]);
        assert_eq!(a.combine(b), (0.625, 0.25));
        assert_eq!(b.combine(a), a.combine(b));
        let zero = Material::from_properties([1.0, 1.0, 1.0, 0.0, 0.0, 0.0]);
        assert_eq!(zero.combine(zero), (0.0, 0.0));
        let invalid = Material::from_properties([1.0, f32::NAN, f32::INFINITY, 1.0, 1.0, 0.0]);
        assert_eq!(invalid.combine(zero), (0.0, 0.0));
    }
}

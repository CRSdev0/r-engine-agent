//! Mass properties of welded subtrees, in the coordinates of their immediate parent.
use glam::{Affine3A, Mat3, Vec3};
use super::super::joints::SiblingOrder;

struct Member {
    edge: Option<(usize, Affine3A)>,
    order: SiblingOrder,
    own_centre: Vec3,
    own_mass: f32,
    centre: Vec3,
    mass: f32,
}

/// The stored joint order is breadth-first. A reverse pass completes a child before its parent.
#[derive(Default)]
pub(crate) struct CompoundMass {
    members: Vec<Member>,
    order: Vec<usize>,
}

fn transform_point(frame: Affine3A, p: Vec3) -> Vec3 {
    if p == Vec3::ZERO { frame.translation.into() } else { frame.transform_point3(p) }
}

pub(super) fn shifted(inertia: Mat3, r: Vec3, mass: f32) -> Mat3 {
    let sq = r * r;
    let (xy, xz, yz) = (-r.x * r.y, -r.x * r.z, -r.y * r.z);
    let shift = Mat3::from_cols(Vec3::new(sq.y + sq.z, xy, xz), Vec3::new(xy, sq.x + sq.z, yz), Vec3::new(xz, yz, sq.x + sq.y));
    inertia + shift * mass
}

impl CompoundMass {
    pub(crate) fn clear(&mut self) { self.members.clear(); }

    pub(in crate::world) fn push(&mut self, edge: Option<(usize, Affine3A)>, own_centre: Vec3, own_mass: f32, order: SiblingOrder) {
        self.members.push(Member { edge, order, own_centre, own_mass, centre: Vec3::ZERO, mass: 0.0 });
    }

    /// Combined mass, root-local center, and its offset from the root part's own center of mass.
    pub(crate) fn reduce(&mut self) -> (f32, Vec3, Vec3) {
        for member in &mut self.members { member.mass = 0.0; member.centre = Vec3::ZERO; }
        // Each contiguous group contains the children of one parent in the stored joint tree.
        self.order.clear();
        self.order.extend(0..self.members.len());
        let members = &self.members;
        for siblings in self.order.chunk_by_mut(|&a, &b| members[a].edge.map(|e| e.0) == members[b].edge.map(|e| e.0)) {
            if siblings.len() < 2 { continue; }
            let priority = |i: usize| members[i].order.priority;
            if siblings.iter().all(|&i| members[i].order.released != 0) {
                // Both 0.749 release-order probes: accumulate in release order, exchanging
                // the unique highest-priority child with the last. The fold below walks backwards.
                let high = siblings.iter().map(|&i| priority(i)).max().unwrap();
                if siblings.iter().filter(|&&i| priority(i) == high).count() == 1 {
                    siblings.sort_unstable_by_key(|&i| std::cmp::Reverse(members[i].order.released));
                    let index = siblings.iter().position(|&i| priority(i) == high).unwrap();
                    siblings.swap(0, index);
                    continue;
                }
            }
            // Where a release was unobserved, preserve the priority and joint-list traversal.
            siblings.sort_unstable_by_key(|&i| (std::cmp::Reverse(priority(i)), i));
        }
        for &i in self.order.iter().rev() {
            let member = &mut self.members[i];
            let child_mass = member.mass;
            member.mass += member.own_mass;
            // A partial record contributes a NaN mass. Both native weld members then report the root's center.
            if child_mass == 0.0 || member.mass.is_nan() || member.mass <= 0.0 {
                member.centre = member.own_centre;
            } else {
                if member.own_mass != 0.0 { member.centre += member.own_centre * member.own_mass; }
                member.centre *= member.mass.recip();
            }
            if let Some((parent, frame)) = member.edge {
                let mass = member.mass;
                let point = member.centre;
                let parent = &mut self.members[parent];
                parent.mass += mass;
                // A zero-weight child's saved center can be NaN.
                if mass != 0.0 { parent.centre += transform_point(frame, point) * mass; }
            }
        }
        let Some(root) = self.members.first() else { return (0.0, Vec3::ZERO, Vec3::ZERO); };
        let offset = if root.mass <= 0.0 && self.members.len() > 1 { self.unweighted_offset() }
            else if root.mass.is_nan() { Vec3::ZERO } else { root.centre - root.own_centre };
        let centre = if root.mass <= 0.0 { root.own_centre + offset } else { root.centre };
        (root.mass, centre, offset)
    }

    /// Preserve the unweighted center read for an assembly of zero mass.
    fn unweighted_offset(&self) -> Vec3 {
        let root = self.members[0].own_centre;
        let mut frames = Vec::with_capacity(self.members.len());
        let mut sum = Vec3::ZERO;
        for member in &self.members {
            let frame = member.edge.map_or(Affine3A::IDENTITY, |(parent, edge)| frames[parent] * edge);
            frames.push(frame);
            sum += transform_point(frame, member.own_centre) - root;
        }
        sum / self.members.len() as f32
    }

    /// Fold the part tensors around the centers computed by reduce. In the native three-member
    /// branches each child adds its rotated inertia and parallel-axis term together in the same sibling order.
    pub(super) fn inertia(&self, tensors: &mut [Mat3]) -> Mat3 {
        debug_assert_eq!(tensors.len(), self.members.len());
        for (tensor, member) in tensors.iter_mut().zip(&self.members) {
            *tensor = shifted(*tensor, member.own_centre - member.centre, member.own_mass);
        }
        for &i in self.order.iter().skip(1).rev() {
            let member = &self.members[i];
            let (parent, frame) = member.edge.expect("non-root joint edge");
            let rotation = Mat3::from(frame.matrix3);
            let rotated = rotation * tensors[i] * rotation.transpose();
            let offset = transform_point(frame, member.centre) - self.members[parent].centre;
            tensors[parent] += shifted(rotated, offset, member.mass);
        }
        tensors.first().copied().unwrap_or(Mat3::ZERO)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_priority_selects_the_recorded_sum() {
        for (priorities, bits) in [([-10, -20, -30], 18.416_666_f32.to_bits()), ([-20, -30, -10], 18.416_668_f32.to_bits())] {
            let mut compound = CompoundMass::default();
            compound.push(None, Vec3::ZERO, 4.0 / 3.0, SiblingOrder { priority: 100, released: 0 });
            for (mass, priority) in [6.25, 4.0 / 3.0, 9.5].into_iter().zip(priorities) {
                compound.push(Some((0, Affine3A::IDENTITY)), Vec3::ZERO, mass, SiblingOrder { priority, released: 0 });
            }
            assert_eq!(compound.reduce().0.to_bits(), bits);
        }
    }
}

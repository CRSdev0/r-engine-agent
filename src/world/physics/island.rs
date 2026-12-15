//! Connected components of awake bodies. Static anchors can support several independent islands.
use super::body::BodyId;
use crate::InstanceId;

/// Studio 0.749 s06/s27/s33: independent bodies share a block-diagonal
/// batch. Connected mobile components of the same width share a solve ID
/// and each component keeps its own island.
#[derive(Default)]
pub(super) struct SolveGroups {
    groups: Vec<SolveGroup>,
}

struct SolveGroup {
    world: InstanceId,
    stride: usize,
    coupled: bool,
    first: u32,
    islands: u32,
}

impl SolveGroups {
    pub fn clear(&mut self) { self.groups.clear(); }

    pub fn sizes(&self) -> impl ExactSizeIterator<Item = u32> + '_ {
        self.groups.iter().map(|group| group.islands)
    }

    /// Return the island's storage slot, solve ID and index within that solve.
    pub fn assign(&mut self, world: InstanceId, stride: usize, coupled: bool, next: u32) -> (u32, usize, u32) {
        for (solve, group) in self.groups.iter_mut().enumerate() {
            if group.world != world || group.stride != stride || group.coupled != coupled { continue; }
            if !coupled { return (group.first, solve, 0); }
            let index = group.islands;
            group.islands += 1;
            return (next, solve, index);
        }
        let solve = self.groups.len();
        self.groups.push(SolveGroup { world, stride, coupled, first: next, islands: 1 });
        (next, solve, 0)
    }

    pub fn batch(&self, world: InstanceId, stride: usize) -> Option<u32> {
        self.groups.iter().find(|g| g.world == world && g.stride == stride && !g.coupled).map(|g| g.first)
    }
}

#[derive(Default)]
pub(super) struct Islands {
    parent: Vec<BodyId>,
    pub quiet: Vec<bool>,
    pub stride: Vec<usize>,
    pub rate_change: Vec<Option<super::rows::RateChange>>,
}

impl Islands {
    pub fn begin(&mut self, count: usize, awake: &[BodyId]) {
        self.parent.resize(count, 0);
        self.quiet.resize(count, false);
        self.stride.resize(count, 4);
        self.rate_change.resize(count, None);
        for &id in awake {
            self.activate(id);
        }
    }

    pub fn activate(&mut self, id: BodyId) {
        self.parent[id] = id;
        self.quiet[id] = true;
        self.stride[id] = 4;
        self.rate_change[id] = None;
    }

    pub fn root(&mut self, mut id: BodyId) -> BodyId {
        while self.parent[id] != id {
            self.parent[id] = self.parent[self.parent[id]];
            id = self.parent[id];
        }
        id
    }

    pub fn join(&mut self, a: BodyId, b: BodyId) {
        let (a, b) = (self.root(a), self.root(b));
        self.parent[a.max(b)] = a.min(b);
        self.stride[a.min(b)] = self.stride[a].min(self.stride[b]);
    }
}

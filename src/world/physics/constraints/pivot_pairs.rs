use crate::InstanceId;

/// Exact endpoint parts with an enabled hinge, socket or universal joint.
/// Several joints may own one exclusion, in either attachment order.
#[derive(Default)]
pub(in crate::world::physics) struct PivotPairs {
    pairs: Vec<((InstanceId, InstanceId), usize)>,
    changed: Vec<(InstanceId, InstanceId)>,
}

impl PivotPairs {
    pub fn contains(&self, a: InstanceId, b: InstanceId) -> bool {
        !self.pairs.is_empty()
            && self.pairs.binary_search_by_key(&(a.min(b), a.max(b)), |entry| entry.0).is_ok()
    }

    pub fn edit(&mut self, [a, b]: [InstanceId; 2], added: bool) {
        let pair = (a.min(b), a.max(b));
        match self.pairs.binary_search_by_key(&pair, |entry| entry.0) {
            Ok(at) if added => {
                self.pairs[at].1 += 1;
                return;
            }
            Ok(at) if self.pairs[at].1 > 1 => {
                self.pairs[at].1 -= 1;
                return;
            }
            Ok(at) => { self.pairs.remove(at); }
            Err(at) if added => self.pairs.insert(at, (pair, 1)),
            Err(_) => return,
        }
        // A second transition before physics runs restores the published state.
        match self.changed.binary_search(&pair) {
            Ok(at) => { self.changed.remove(at); }
            Err(at) => self.changed.insert(at, pair),
        }
    }

    pub fn has_changes(&self) -> bool { !self.changed.is_empty() }

    pub fn drain_changes(&mut self) -> impl Iterator<Item = (InstanceId, InstanceId)> + '_ {
        self.changed.drain(..)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_only_changes_to_the_published_pair_set() {
        let a = InstanceId { index: 1, generation: 1 };
        let b = InstanceId { index: 2, generation: 1 };
        let c = InstanceId { index: 2, generation: 2 };
        let mut pairs = PivotPairs::default();
        pairs.edit([b, a], true);
        pairs.edit([a, b], true);
        pairs.edit([a, c], true);
        pairs.edit([c, a], false);
        assert!(pairs.drain_changes().eq([(a, b)]));
        pairs.edit([a, b], false);
        assert!(pairs.contains(b, a));
        assert!(!pairs.has_changes());
        pairs.edit([b, a], false);
        pairs.edit([a, c], true);
        assert!(!pairs.contains(a, b));
        assert!(pairs.contains(c, a));
        assert!(pairs.drain_changes().eq([(a, b), (a, c)]));
    }
}

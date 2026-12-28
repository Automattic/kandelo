//! Memoized call selection for one frozen policy, never return/throw effects.

use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

use super::{Invocation, PolicyTargets, Value};
use crate::streaming::ProgramPoint;

pub(super) type Key = (ProgramPoint, Invocation, Value, bool);

/// Charge for one call site, or for one list: its key, its headers and a
/// conservative share of the collection that holds it.
const ENTRY_BYTES: usize = 192;

#[derive(Default)]
pub(super) struct ResolvedTargetCache {
    values: BTreeMap<Key, PolicyTargets>,
    /// WHY: thousands of call sites of one function type share one list of
    /// thousands of targets. A copy for each site would fill any budget.
    lists: HashSet<Arc<[u32]>>,
    bytes: usize,
}

impl ResolvedTargetCache {
    pub(super) fn get(&self, key: &Key) -> Option<PolicyTargets> {
        self.values.get(key).cloned()
    }

    /// Remember `targets` and make it use the shared copy of its list.
    pub(super) fn insert(&mut self, key: Key, targets: &mut PolicyTargets, limit: usize) {
        if self.values.contains_key(&key) {
            return;
        }
        let list_bytes = targets
            .functions
            .len()
            .saturating_mul(4)
            .saturating_add(ENTRY_BYTES);
        // Oversized groups use the original query path; caching cannot reject
        // a valid call or retain an unbounded caller-by-target matrix.
        if list_bytes.saturating_add(ENTRY_BYTES) > limit {
            return;
        }
        let mut charge = ENTRY_BYTES;
        if let Some(shared) = self.lists.get(&targets.functions) {
            targets.functions = Arc::clone(shared);
        } else {
            charge += list_bytes;
        }
        if charge > limit.saturating_sub(self.bytes) {
            self.values.clear();
            self.lists.clear();
            self.bytes = 0;
            charge = ENTRY_BYTES + list_bytes;
        }
        self.lists.insert(Arc::clone(&targets.functions));
        self.values.insert(key, targets.clone());
        self.bytes += charge;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_sites_share_one_target_list() {
        let mut cache = ResolvedTargetCache::default();
        let limit = 4 * 1000 + 101 * ENTRY_BYTES;
        for site in 0..100 {
            let mut targets = PolicyTargets {
                functions: (0..1000).collect(),
                external: false,
                cut: false,
            };
            let key = (
                ProgramPoint {
                    function: site,
                    offset: 0,
                },
                Invocation::Indirect { table: 0, ty: 0 },
                Value::Unknown,
                false,
            );
            cache.insert(key, &mut targets, limit);
        }
        assert_eq!((cache.values.len(), cache.lists.len()), (100, 1));
        assert_eq!(cache.bytes, limit);
    }
}

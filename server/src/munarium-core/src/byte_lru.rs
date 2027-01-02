// SPDX-License-Identifier: Apache-2.0
//! A cache bounded by the bytes it holds.

use std::borrow::Borrow;
use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::sync::Arc;

/// Charged for every entry besides the size its owner states: the key twice
/// by reference, the value's own fields and the two map slots.
pub const ENTRY_BYTES: usize = 256;

/// Keeps results that can be made again. Each entry states its size, and the
/// entry that was unused for longest leaves first. An entry larger than the
/// whole limit is not kept, so a limit of zero keeps nothing.
#[derive(Debug)]
pub struct ByteLru<K, V> {
    limit: usize,
    bytes: usize,
    clock: u64,
    entries: HashMap<Arc<K>, Entry<V>>,
    // Last use to key, oldest first.
    uses: BTreeMap<u64, Arc<K>>,
}

#[derive(Debug)]
struct Entry<V> {
    value: V,
    size: usize,
    used: u64,
}

impl<K: Hash + Eq, V> ByteLru<K, V> {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            bytes: 0,
            clock: 0,
            entries: HashMap::new(),
            uses: BTreeMap::new(),
        }
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Bytes charged for the entries present. Never above the limit.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Whether an entry of this size would be kept.
    pub fn fits(&self, size: usize) -> bool {
        size.saturating_add(ENTRY_BYTES) <= self.limit
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get<Q>(&mut self, key: &Q) -> Option<&V>
    where
        Arc<K>: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let entry = self.entries.get_mut(key)?;
        self.clock += 1;
        if let Some(key) = self.uses.remove(&entry.used) {
            self.uses.insert(self.clock, key);
        }
        entry.used = self.clock;
        Some(&entry.value)
    }

    /// Returns whether the entry was kept.
    pub fn insert(&mut self, key: K, value: V, size: usize) -> bool {
        self.remove(&key);
        if !self.fits(size) {
            return false;
        }
        let size = size + ENTRY_BYTES;
        while self.bytes > self.limit - size {
            let Some((_, oldest)) = self.uses.pop_first() else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.bytes -= entry.size;
            }
        }
        self.clock += 1;
        let used = self.clock;
        let key = Arc::new(key);
        self.uses.insert(used, key.clone());
        self.entries.insert(key, Entry { value, size, used });
        self.bytes += size;
        true
    }

    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        Arc<K>: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let entry = self.entries.remove(key)?;
        self.uses.remove(&entry.used);
        self.bytes -= entry.size;
        Some(entry.value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: usize = 1_000;

    #[test]
    fn the_entry_unused_for_longest_leaves_first() {
        let mut cache = ByteLru::new(3 * (SMALL + ENTRY_BYTES));
        for key in ["a", "b", "c"] {
            assert!(cache.insert(key, key, SMALL));
        }
        assert_eq!(cache.bytes(), cache.limit());
        assert_eq!(cache.get(&"a"), Some(&"a"));
        assert!(cache.insert("d", "d", SMALL));
        assert_eq!(cache.get(&"b"), None);
        // A large entry displaces as many as it needs and no more.
        assert!(cache.insert("e", "e", 2 * SMALL));
        assert_eq!(
            (cache.get(&"c").copied(), cache.get(&"a").copied()),
            (None, None)
        );
        assert_eq!(
            (cache.get(&"d").copied(), cache.get(&"e").copied()),
            (Some("d"), Some("e"))
        );
        assert_eq!(cache.bytes(), 3 * SMALL + 2 * ENTRY_BYTES);
    }

    #[test]
    fn replacement_and_removal_return_their_bytes() {
        let mut cache = ByteLru::new(10 * SMALL);
        assert!(cache.insert("a", 1, 5 * SMALL));
        assert!(cache.insert("a", 2, SMALL));
        assert_eq!((cache.len(), cache.bytes()), (1, SMALL + ENTRY_BYTES));
        assert_eq!(cache.remove(&"a"), Some(2));
        assert_eq!(cache.remove(&"a"), None);
        assert_eq!((cache.len(), cache.bytes()), (0, 0));
        assert!(cache.uses.is_empty());
    }

    #[test]
    fn an_entry_above_the_limit_is_not_kept_and_displaces_nothing() {
        let mut cache = ByteLru::new(2 * SMALL);
        assert!(cache.insert("a", 1, SMALL));
        assert!(!cache.insert("b", 2, 2 * SMALL));
        assert!(!cache.insert("c", 3, usize::MAX));
        assert_eq!((cache.len(), cache.get(&"a")), (1, Some(&1)));
        // The refused value replaces an older one of the same key.
        assert!(!cache.insert("a", 4, 2 * SMALL));
        assert_eq!((cache.bytes(), cache.get(&"a")), (0, None));
        let mut off = ByteLru::new(0);
        assert!(!off.insert("a", 1, 0));
        assert!(off.is_empty());
    }
}

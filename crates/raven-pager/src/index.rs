// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Sparse ordered index for provider and backing records. Like the page
//! table in `PagerObject`, a missing key can fail allocation before any
//! owner is published. Monotonic IDs append in the common case.

use alloc::{collections::TryReserveError, vec::Vec};

/// Entries are sorted by key and never referenced by storage address.
pub struct SparseIndex<K, V>(Vec<(K, V)>);

impl<K: Ord, V> Default for SparseIndex<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Ord, V> SparseIndex<K, V> {
    /// Create an empty, unallocated table.
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    fn position(&self, key: &K) -> Result<usize, usize> {
        self.0.binary_search_by(|(k, _)| k.cmp(key))
    }

    /// Reserve a new entry before acquiring a lease or changing state.
    pub fn reserve_entry(&mut self) -> Result<(), TryReserveError> {
        self.0.try_reserve(1)
    }

    /// Publish a fresh key after `reserve_entry` under the same lock.
    pub fn insert_reserved(&mut self, key: K, value: V) {
        let pos = self.position(&key).expect_err("duplicate provider key");
        assert!(self.0.len() < self.0.capacity(), "unreserved provider key");
        self.0.insert(pos, (key, value));
    }

    /// Borrow an existing record or create a fresh one.
    pub fn get_or_try_insert(
        &mut self,
        key: K,
        make: impl FnOnce() -> V,
    ) -> Result<&mut V, TryReserveError> {
        let pos = match self.position(&key) {
            Ok(pos) => pos,
            Err(pos) => {
                self.reserve_entry()?;
                self.0.insert(pos, (key, make()));
                pos
            }
        };
        Ok(&mut self.0[pos].1)
    }

    /// Borrow a record by identity.
    pub fn get(&self, key: &K) -> Option<&V> {
        Some(&self.0[self.position(key).ok()?].1)
    }

    /// Mutably borrow a record by identity.
    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let pos = self.position(key).ok()?;
        Some(&mut self.0[pos].1)
    }

    /// Remove exactly one live record, retaining table capacity.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        let pos = self.position(key).ok()?;
        Some(self.0.remove(pos).1)
    }

    /// Visit live records in key order.
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.0.iter().map(|(_, value)| value)
    }

    /// Number of live records.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether all records have retired.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Drop all records and their backing storage on revocation.
    pub fn clear(&mut self) {
        self.0 = Vec::new();
    }
}

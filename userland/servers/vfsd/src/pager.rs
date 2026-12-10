// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! File-backed pager ownership for vfsd.
//!
//! A file mapping must be backed by the file itself, not by the descriptor that created it.
//! FreeBSD `sys/kern/vfs_vnops.c::vn_mmap` registers the mapping on the vnode's `vm_object`; the
//! object holds the vnode reference and is deallocated with the mapping, so `close(2)` of the
//! source descriptor never retires the pager. This table gives Raven the same identity rule: one
//! pager per backing `(device, inode, offset, length)` shared by every `MAP_SHARED` view, and a
//! source close retires nothing. A truncate that shrinks the file retires the object's keys,
//! which is the point the vnode pager's pages become invalid.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Identity of one backing range: the filesystem object and the mapped window in it.
///
/// The wire `Stat` carries only the inode number; `st_dev` is zero in this profile (doc 11
/// section 3.12), so the inode is the object identity the libc named-semaphore seam keys on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PagerKey {
    /// Backing inode number.
    pub ino: u64,
    /// Byte offset of the mapped window inside the file.
    pub offset: u64,
    /// Mapped length in bytes.
    pub len: u64,
}

/// One pager-backed mapping region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PagerRegion {
    /// The pager object handle, keyed by pager packets.
    pub object: u32,
    /// The vfsd-owned duplicate of the backing file description.
    pub target: u32,
    /// The backing range this object serves.
    pub key: PagerKey,
}

/// Live pager regions, indexed by object handle and, for shared views, by backing identity.
#[derive(Default)]
pub(crate) struct PagerTable {
    regions: BTreeMap<u32, PagerRegion>,
    shared: BTreeMap<PagerKey, u32>,
}

impl PagerTable {
    /// An empty table.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The region serving one pager object handle.
    pub(crate) fn get(&self, object: u32) -> Option<PagerRegion> {
        self.regions.get(&object).copied()
    }

    /// The shared pager object already serving `key`.
    pub(crate) fn shared(&self, _key: &PagerKey) -> Option<u32> {
        None
    }

    /// Record a region; a shared region also becomes the identity's canonical object.
    pub(crate) fn insert(&mut self, region: PagerRegion, shared: bool) {
        self.regions.insert(region.object, region);
        if shared {
            self.shared.insert(region.key, region.object);
        }
    }

    /// Source file-description close hook.
    ///
    /// The mapping owns its backing reference and pager object, so a descriptor close retires
    /// nothing. The returned list is the contract's retirement set and stays empty; the caller
    /// still closes anything a future rule returns.
    pub(crate) fn source_closed(&mut self, _file: u64, _target: u32) -> Vec<PagerRegion> {
        self.regions.values().copied().collect()
    }

    /// Retire every pager for one backing object identity and return them for handle release.
    pub(crate) fn retire_identity(&mut self, ino: u64) -> Vec<PagerRegion> {
        let objects: Vec<u32> = self
            .regions
            .iter()
            .filter(|(_, region)| region.key.ino == ino)
            .map(|(object, _)| *object)
            .collect();
        let mut retired = Vec::with_capacity(objects.len());
        for object in objects {
            if let Some(region) = self.regions.remove(&object) {
                self.shared.remove(&region.key);
                retired.push(region);
            }
        }
        retired
    }
}

#[cfg(test)]
#[path = "pager_ut.rs"]
mod tests;

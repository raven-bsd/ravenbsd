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

use raven_abi::types::Rights;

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

/// Rights attached to the pager object returned for one file mapping.
///
/// FreeBSD `sys/kern/vfs_vnops.c::vn_mmap` takes a shared mapping's write permission from the
/// backing open (`FWRITE`); a private view is copy-on-write and never needs `WRITE` on the
/// backing object. The kernel rejects a shared writable mapping whose object lacks `WRITE`.
pub(crate) fn mmap_object_rights(writable: bool) -> Rights {
    let mut rights = Rights::READ.union(Rights::MAP);
    if writable {
        rights = rights.union(Rights::WRITE);
    }
    rights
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
    /// Whether `target` carries `WRITE` for a shared writable view.
    pub writable: bool,
}

/// Prefetched read-only mapping ranges.
///
/// A read-only file view is immutable for the lifetime of its mapping: a write to the file
/// retires the cache entry, and a client write to a `MAP_PRIVATE` view is a kernel COW page,
/// never a write to this object. Sharing the prefetched object removes the per-page pager round
/// trip for every process that maps the same release library.
#[derive(Default)]
pub(crate) struct PageCache {
    objects: BTreeMap<PagerKey, u32>,
}

impl PageCache {
    /// An empty cache.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The prefetched object for one range, if present.
    #[allow(dead_code)]
    pub(crate) fn get(&self, key: &PagerKey) -> Option<u32> {
        self.objects.get(key).copied()
    }

    /// Install one prefetched object, returning any previous object for the same range.
    #[allow(dead_code)]
    pub(crate) fn insert(&mut self, key: PagerKey, object: u32) -> Option<u32> {
        self.objects.insert(key, object)
    }

    /// Drop every range of one backing inode, returning the objects to close.
    pub(crate) fn retire_ino(&mut self, ino: u64) -> Vec<u32> {
        let keys: Vec<PagerKey> = self
            .objects
            .keys()
            .filter(|key| key.ino == ino)
            .copied()
            .collect();
        keys.into_iter()
            .filter_map(|key| self.objects.remove(&key))
            .collect()
    }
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
    pub(crate) fn shared(&self, key: &PagerKey) -> Option<u32> {
        self.shared.get(key).copied()
    }

    /// Give a shared region a writable backing and return the old target for release.
    ///
    /// A pager created from a read-only open shares its identity with a later writable open of
    /// the same file range. The later open is the one that can authorize writeback, so its
    /// target replaces the read-only duplicate; the caller closes the returned handle.
    pub(crate) fn upgrade_shared(&mut self, object: u32, target: u32) -> Option<u32> {
        let region = self.regions.get_mut(&object)?;
        if region.writable {
            return None;
        }
        let previous = region.target;
        region.target = target;
        region.writable = true;
        Some(previous)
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
        Vec::new()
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

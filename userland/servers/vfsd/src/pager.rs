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
use raven_pager::backing::{FileKey, LeaseToken};

/// Identity of one backing range: the filesystem object and the mapped window in it.
///
/// The wire `Stat` carries only the inode number; `st_dev` is zero in this profile (doc 11
/// section 3.12), so the inode is the object identity the libc named-semaphore seam keys on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PagerKey {
    /// Live file identity: provider instance, inode and incarnation.
    pub file: FileKey,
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

/// Live pager regions, indexed by object handle and, for shared views, by backing identity.
#[derive(Default)]
pub(crate) struct PagerTable {
    regions: BTreeMap<u32, (PagerRegion, LeaseToken)>,
    shared: BTreeMap<FileKey, u32>,
    next_lease: u64,
}

impl PagerTable {
    /// An empty table.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn lease(&mut self) -> LeaseToken {
        let raw = if self.next_lease == 0 {
            1
        } else {
            self.next_lease
        };
        self.next_lease = raw.saturating_add(1);
        LeaseToken::new(raw).expect("nonzero lease")
    }

    /// The region serving one pager object handle.
    pub(crate) fn get(&self, object: u32) -> Option<PagerRegion> {
        self.regions.get(&object).map(|(region, _)| *region)
    }

    /// Live pager regions (lifetime baseline).
    pub(crate) fn live(&self) -> usize {
        self.regions.len()
    }

    /// Live shared backing identities (lifetime baseline).
    pub(crate) fn live_shared(&self) -> usize {
        self.shared.len()
    }

    /// Live regions for the VF05 identity diagnostic.
    pub(crate) fn live_regions(&self) -> Vec<(u32, FileKey, u64, u64, u64)> {
        self.regions
            .iter()
            .map(|(object, (region, lease))| {
                (
                    *object,
                    region.key.file,
                    region.key.offset,
                    region.key.len,
                    lease.get(),
                )
            })
            .collect()
    }

    /// The shared pager object already serving `key`.
    pub(crate) fn shared(&self, key: &PagerKey) -> Option<u32> {
        self.shared.get(&key.file).copied()
    }

    /// Give a shared region a writable backing and return the old target for release.
    ///
    /// A pager created from a read-only open shares its identity with a later writable open of
    /// the same file range. The later open is the one that can authorize writeback, so its
    /// target replaces the read-only duplicate; the caller closes the returned handle.
    pub(crate) fn upgrade_shared(&mut self, object: u32, target: u32) -> Option<u32> {
        let (region, _) = self.regions.get_mut(&object)?;
        if region.writable {
            return None;
        }
        let previous = region.target;
        region.target = target;
        region.writable = true;
        Some(previous)
    }

    /// Record a region and assign its exact lease; a shared region also becomes canonical.
    pub(crate) fn insert(&mut self, region: PagerRegion, shared: bool) -> LeaseToken {
        let lease = self.lease();
        if shared {
            self.shared.insert(region.key.file, region.object);
        }
        self.regions.insert(region.object, (region, lease));
        lease
    }

    /// Remove the region carrying exactly this lease.
    pub(crate) fn release_lease(&mut self, lease: LeaseToken) -> Option<(PagerRegion, LeaseToken)> {
        let object = self
            .regions
            .iter()
            .find(|(_, (_, assigned))| *assigned == lease)
            .map(|(object, _)| *object)?;
        self.release(object)
    }

    /// Remove one object and return its region and exact lease for retirement.
    pub(crate) fn release(&mut self, object: u32) -> Option<(PagerRegion, LeaseToken)> {
        let (region, lease) = self.regions.remove(&object)?;
        if self.shared.get(&region.key.file) == Some(&object) {
            self.shared.remove(&region.key.file);
        }
        Some((region, lease))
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
    pub(crate) fn retire_identity(&mut self, ino: u64) -> Vec<(PagerRegion, LeaseToken)> {
        let objects: Vec<u32> = self
            .regions
            .iter()
            .filter(|(_, (region, _))| region.key.file.ino == ino)
            .map(|(object, _)| *object)
            .collect();
        let mut retired = Vec::with_capacity(objects.len());
        for object in objects {
            if let Some(region) = self.release(object) {
                retired.push(region);
            }
        }
        retired
    }
}

#[cfg(test)]
#[path = "pager_ut.rs"]
mod tests;

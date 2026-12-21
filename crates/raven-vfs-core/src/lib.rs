// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure mount table and path routing for `vfsd`.
//!
//! The table matches whole path components only: `/tmp` matches `/tmp/a` and
//! `/tmp` but not `/tmpx`.  Nested mounts are allowed; the longest matching
//! mount wins.  The server receives a path relative to its mount root (the root
//! mount maps `/a` to `a`).
//!
//! One route publication is immutable.  A pivot replaces the root row and keeps
//! every other row identity, so an open descriptor or a held anchor never sees
//! its mount id change.  Leases pin a row until the last descriptor or mapping
//! anchor releases it; an ordinary unmount is refused while a lease or a
//! dependent child mount remains.
//!
//! This crate is `no_std` + `alloc`, never allocates while resolving a path and
//! never panics on client input.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

fn valid_exec_policy(policy: u32) -> bool {
    policy & !(raven_abi::exec::MOUNT_NOEXEC | raven_abi::exec::MOUNT_NOSUID) == 0
}

pub mod lanes;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_proto_fs::{
    DIRENT_ALIGN, DIRENT_HEADER_LEN, DT_DIR, DirEntry, DirEntryHeader, DirEntryIter, MAX_PATH,
    normalize_absolute,
};

/// Maximum number of simultaneous mounts.
pub const MAX_MOUNTS: usize = 32;

/// Aggregate budget for immutable merged-directory snapshots.
pub const SNAPSHOT_BUDGET: usize = 8 * 1024 * 1024;

/// Default mount table written to `/etc/mounts`.
pub const DEFAULT_MOUNTS: &[(&str, &str)] = &[
    ("/", "initfs:"),
    ("/tmp", "ramfs:"),
    ("/dev/null", "null:"),
    ("/dev/zero", "zero:"),
    ("/dev/random", "rand:"),
];

/// Boot-unique mount identity.
///
/// The allocator is checked and monotonic for the lifetime of the machine; a
/// removed or detached row never makes its id available again.
pub type MountId = u64;

static NEXT_MOUNT_ID: AtomicU64 = AtomicU64::new(1);

fn allocate_mount_id() -> Result<MountId, Errno> {
    NEXT_MOUNT_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map_err(|_| Errno::ENFILE)
}

#[cfg(test)]
fn checked_next_id(current: MountId) -> Result<MountId, Errno> {
    current.checked_add(1).ok_or(Errno::ENFILE)
}

/// One mounted scheme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// Stable mount id (never reused within one boot).
    pub id: MountId,
    /// Absolute, normalized mount point.
    pub path: String,
    /// Scheme name including the trailing colon.
    pub scheme: String,
    /// Kernel execution flags, immutable for this mount id.
    pub exec_policy: u32,
}

/// A live lease on one mount row.
///
/// The token is proof that the row may route new work.  A pivot can detach the
/// old root while a lease keeps its contents and scheme reachable through the
/// descriptor that owns the lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MountLease {
    id: MountId,
}

impl MountLease {
    /// The row this lease pins.
    pub const fn id(self) -> MountId {
        self.id
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MountState {
    Routable,
    Closing,
    Detached,
}

#[derive(Clone, Debug)]
struct MountRow {
    mount: Arc<Mount>,
    state: MountState,
    leases: usize,
}

/// An immutable published routing view.
#[derive(Clone, Debug, Default)]
pub struct MountSnapshot {
    mounts: BTreeMap<MountId, Arc<Mount>>,
}

impl MountSnapshot {
    /// Whether two absolute paths resolve to the same mount.
    pub fn same_mount(&self, left: &str, right: &str) -> Result<bool, Errno> {
        let (left_id, _) = self.resolve(left)?;
        let (right_id, _) = self.resolve(right)?;
        Ok(left_id == right_id)
    }

    /// Resolve an absolute, normalized `path` to `(mount_id, path_in_mount)`.
    pub fn resolve<'a>(&self, path: &'a str) -> Result<(MountId, &'a str), Errno> {
        if !path.starts_with('/') {
            return Err(Errno::EINVAL);
        }
        let mut best: Option<(&Mount, &'a str)> = None;
        for mount in self.mounts.values() {
            let suffix = if mount.path == "/" {
                path.get(1..)
            } else if path == mount.path {
                Some("")
            } else if let Some(rest) = path.strip_prefix(mount.path.as_str())
                && rest.starts_with('/')
            {
                rest.get(1..)
            } else {
                None
            };
            let Some(suffix) = suffix else {
                continue;
            };
            if best.is_none_or(|(current, _)| current.path.len() < mount.path.len()) {
                best = Some((mount, suffix));
            }
        }
        best.map(|(mount, suffix)| (mount.id, suffix))
            .ok_or(Errno::ENOENT)
    }

    /// Look up a published mount by id.
    pub fn get(&self, id: MountId) -> Option<&Mount> {
        self.mounts.get(&id).map(|mount| &**mount)
    }

    /// Every published mount, in id order.
    pub fn mounts(&self) -> impl Iterator<Item = &Mount> {
        self.mounts.values().map(|mount| &**mount)
    }

    /// Direct child mounts of `path`, sorted by mount point.
    pub fn mounts_below(&self, path: &str) -> Vec<&Mount> {
        let mut result = Vec::new();
        for mount in self.mounts.values() {
            if mount.path == path {
                continue;
            }
            let relative = if path == "/" {
                mount.path.strip_prefix('/')
            } else {
                mount
                    .path
                    .strip_prefix(path)
                    .and_then(|rest| rest.strip_prefix('/'))
            };
            if relative.is_some_and(|rest| !rest.is_empty() && !rest.contains('/')) {
                result.push(&**mount);
            }
        }
        result.sort_by(|left, right| left.path.cmp(&right.path));
        result
    }

    /// Number of published mounts.
    pub fn len(&self) -> usize {
        self.mounts.len()
    }

    /// Whether the published view has no mounts.
    pub fn is_empty(&self) -> bool {
        self.mounts.is_empty()
    }
}

/// The mount table.
#[derive(Clone, Debug)]
pub struct MountTable {
    mounts: BTreeMap<MountId, MountRow>,
    published: Arc<MountSnapshot>,
}

impl Default for MountTable {
    fn default() -> Self {
        Self::new()
    }
}

impl MountTable {
    /// Create an empty table.
    pub fn new() -> Self {
        Self {
            mounts: BTreeMap::new(),
            published: Arc::new(MountSnapshot::default()),
        }
    }

    /// Publish a fresh immutable routing view from the routable rows.
    fn publish(&mut self) {
        let mut mounts = BTreeMap::new();
        for (id, row) in &self.mounts {
            if row.state == MountState::Routable {
                mounts.insert(*id, Arc::clone(&row.mount));
            }
        }
        self.published = Arc::new(MountSnapshot { mounts });
    }

    /// The current immutable routing view.
    pub fn snapshot(&self) -> Arc<MountSnapshot> {
        Arc::clone(&self.published)
    }

    /// Mount `scheme` at `path` and return the stable mount id.
    ///
    /// `path` must be absolute and already normalized.  A duplicate mount point
    /// is `EEXIST`; a full table is `ENOSPC`; a scheme without a non-empty name
    /// and a trailing colon is `EINVAL`.
    pub fn mount(&mut self, path: &str, scheme: &str) -> Result<MountId, Errno> {
        self.mount_with_policy(path, scheme, 0)
    }

    /// Publish a mount with explicit executable policy.
    pub fn mount_with_policy(
        &mut self,
        path: &str,
        scheme: &str,
        exec_policy: u32,
    ) -> Result<MountId, Errno> {
        if normalized(path)? != path || !valid_scheme(scheme) || !valid_exec_policy(exec_policy) {
            return Err(Errno::EINVAL);
        }
        if self
            .mounts
            .values()
            .any(|row| row.state == MountState::Routable && row.mount.path == path)
        {
            return Err(Errno::EEXIST);
        }
        if self.published.len() >= MAX_MOUNTS {
            return Err(Errno::ENOSPC);
        }
        let id = allocate_mount_id()?;
        self.mounts.insert(
            id,
            MountRow {
                mount: Arc::new(Mount {
                    id,
                    path: path.to_string(),
                    scheme: scheme.to_string(),
                    exec_policy,
                }),
                state: MountState::Routable,
                leases: 0,
            },
        );
        self.publish();
        Ok(id)
    }

    /// Mount the compiled-in defaults; returns the number mounted.
    pub fn mount_defaults(&mut self) -> Result<usize, Errno> {
        for (path, scheme) in DEFAULT_MOUNTS {
            self.mount(path, scheme)?;
        }
        Ok(DEFAULT_MOUNTS.len())
    }

    /// Pin `id` for an OFD, mapping or walk anchor.
    ///
    /// A detached or closing row cannot admit new work.  An unknown row is
    /// `ENOENT`.
    pub fn acquire_lease(&mut self, id: MountId) -> Result<MountLease, Errno> {
        let row = self.mounts.get_mut(&id).ok_or(Errno::ENOENT)?;
        if row.state != MountState::Routable {
            return Err(Errno::ENOENT);
        }
        row.leases = row.leases.checked_add(1).ok_or(Errno::ENFILE)?;
        Ok(MountLease { id })
    }

    /// Release one lease.  A detached row is removed with its last lease.
    pub fn release_lease(&mut self, lease: MountLease) -> Result<(), Errno> {
        let remove = {
            let row = self.mounts.get_mut(&lease.id).ok_or(Errno::ENOENT)?;
            if row.leases == 0 {
                return Err(Errno::EINVAL);
            }
            row.leases -= 1;
            row.state == MountState::Detached && row.leases == 0
        };
        if remove {
            self.mounts.remove(&lease.id);
        }
        Ok(())
    }

    /// Live leases on `id`.
    pub fn lease_count(&self, id: MountId) -> usize {
        self.mounts.get(&id).map_or(0, |row| row.leases)
    }

    /// Live leases across every row, including a detached root held by an old OFD.
    pub fn lease_total(&self) -> usize {
        self.mounts.values().map(|row| row.leases).sum()
    }

    /// Replace the root mount with `scheme`, preserving every other row and id.
    ///
    /// With a held lease the old root becomes [`MountState::Detached`]: its
    /// held descriptors continue to reach the old provider, but the published
    /// route no longer offers it to new global opens.  Without a lease the old
    /// root is removed immediately.  The new root always receives a fresh
    /// checked id; no row changes identity.
    pub fn replace_root(&mut self, scheme: &str) -> Result<MountId, Errno> {
        self.replace_root_with_policy(scheme, 0)
    }

    /// Replace the root with a fresh mount identity and policy.
    pub fn replace_root_with_policy(
        &mut self,
        scheme: &str,
        exec_policy: u32,
    ) -> Result<MountId, Errno> {
        if !valid_scheme(scheme) || !valid_exec_policy(exec_policy) {
            return Err(Errno::EINVAL);
        }
        let previous = self
            .mounts
            .iter()
            .find_map(|(id, row)| {
                (row.state == MountState::Routable && row.mount.path == "/").then_some(*id)
            })
            .ok_or(Errno::ENOENT)?;
        let detach = self
            .mounts
            .get(&previous)
            .is_some_and(|row| row.leases != 0);
        if detach {
            if let Some(row) = self.mounts.get_mut(&previous) {
                row.state = MountState::Detached;
            }
        } else {
            self.mounts.remove(&previous);
        }
        let id = allocate_mount_id()?;
        self.mounts.insert(
            id,
            MountRow {
                mount: Arc::new(Mount {
                    id,
                    path: "/".to_string(),
                    scheme: scheme.to_string(),
                    exec_policy,
                }),
                state: MountState::Routable,
                leases: 0,
            },
        );
        self.publish();
        Ok(id)
    }

    /// Unmount `path`.
    ///
    /// Ordinary unmount closes admission for the exact row.  It returns `EBUSY`
    /// and reopens admission while an external lease or a dependent child mount
    /// exists; otherwise it removes only that row.  An unknown mount point is
    /// `ENOENT`.
    pub fn umount(&mut self, path: &str) -> Result<(), Errno> {
        if normalized(path)? != path {
            return Err(Errno::EINVAL);
        }
        let id = self
            .mounts
            .iter()
            .find_map(|(id, row)| {
                (row.state == MountState::Routable && row.mount.path == path).then_some(*id)
            })
            .ok_or(Errno::ENOENT)?;
        let busy = {
            let row = self.mounts.get_mut(&id).ok_or(Errno::ENOENT)?;
            row.state = MountState::Closing;
            row.leases != 0 || self.has_dependents(id)
        };
        if busy {
            if let Some(row) = self.mounts.get_mut(&id) {
                row.state = MountState::Routable;
            }
            return Err(Errno::EBUSY);
        }
        self.mounts.remove(&id);
        self.publish();
        Ok(())
    }

    fn has_dependents(&self, id: MountId) -> bool {
        let Some(path) = self.mounts.get(&id).map(|row| row.mount.path.as_str()) else {
            return false;
        };
        self.mounts.iter().any(|(other, row)| {
            if *other == id || row.state != MountState::Routable {
                return false;
            }
            if path == "/" {
                return true;
            }
            row.mount
                .path
                .strip_prefix(path)
                .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    /// Whether two absolute paths resolve to the same mount.
    ///
    /// POSIX operations that cannot cross filesystems (`link`, `rename`) use this before
    /// forwarding a request to a single server.
    pub fn same_mount(&self, left: &str, right: &str) -> Result<bool, Errno> {
        self.published.same_mount(left, right)
    }

    /// Resolve an absolute, normalized `path` to `(mount_id, path_in_mount)`.
    ///
    /// The mount with the longest whole-component prefix wins.  The returned
    /// suffix has no leading slash; an exact mount point maps to `""`.
    pub fn resolve<'a>(&self, path: &'a str) -> Result<(MountId, &'a str), Errno> {
        self.published.resolve(path)
    }

    /// Look up a mount row by id, including a detached row held by a lease.
    pub fn get(&self, id: MountId) -> Option<&Mount> {
        self.mounts.get(&id).map(|row| &*row.mount)
    }

    /// Every published mount, in id order.
    pub fn mounts(&self) -> impl Iterator<Item = &Mount> {
        self.published.mounts()
    }

    /// Direct child mounts of `path`, sorted by mount point.
    ///
    /// `/` lists `/tmp` but not `/dev/null`; `/tmp` lists `/tmp/x`.
    pub fn mounts_below(&self, path: &str) -> Vec<&Mount> {
        self.published.mounts_below(path)
    }

    /// Return `EXDEV` when a rename crosses mounts, otherwise `Ok(())`.
    pub fn rename(&self, from: &str, to: &str) -> Result<(), Errno> {
        let (from_mount, _) = self.resolve(from)?;
        let (to_mount, _) = self.resolve(to)?;
        if from_mount == to_mount {
            Ok(())
        } else {
            Err(Errno::EXDEV)
        }
    }

    /// Number of published mounts.
    pub fn len(&self) -> usize {
        self.published.len()
    }

    /// Whether the published view is empty.
    pub fn is_empty(&self) -> bool {
        self.published.is_empty()
    }
}

/// One synthetic mount row merged into a directory listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountListing {
    /// Component name of the mount point inside the listed directory.
    pub name: String,
    /// Directory entry type, always [`DT_DIR`] for a mount point.
    pub kind: u8,
}

/// Merge a provider directory stream with the synthetic mount rows visible at open.
///
/// The provider supplies the packed `dirent` records; the broker adds the mount points that
/// covered the directory when the stream snapshot was taken. A provider entry keeps its inode
/// number, but a name that is also a mount point is published exactly once with directory type,
/// so a consumer cannot route the name to the covered file while believing it is a directory.
pub fn merge_dir_listing(provider: &[u8], mounts: &[MountListing]) -> Result<Vec<u8>, Errno> {
    let mut entries: BTreeMap<String, (u64, u8)> = BTreeMap::new();
    for entry in DirEntryIter::new(provider) {
        let entry = entry.map_err(|_| Errno::EPROTO)?;
        let name = core::str::from_utf8(entry.name)
            .map_err(|_| Errno::EINVAL)?
            .to_string();
        entries
            .entry(name)
            .or_insert((entry.header.ino, entry.header.kind));
    }
    for mount in mounts {
        let entry = entries.entry(mount.name.clone()).or_insert((0, mount.kind));
        entry.1 = DT_DIR;
    }
    let mut packed = Vec::new();
    for (name, (ino, kind)) in entries {
        let name_len = u8::try_from(name.len()).map_err(|_| Errno::ENAMETOOLONG)?;
        let entry = DirEntry {
            header: DirEntryHeader {
                ino,
                kind,
                name_len,
                pad: [0; 6],
            },
            name: name.as_bytes(),
        };
        let offset = packed.len();
        packed.resize(offset + entry.encoded_len(), 0);
        entry
            .encode(&mut packed[offset..])
            .map_err(|_| Errno::EPROTO)?;
    }
    Ok(packed)
}

/// Whether `offset` is a record start or the end of a packed directory listing.
///
/// Directory cookies are byte offsets into the immutable listing snapshot. A seek or positional
/// read may only land on a record boundary; anything inside a record is `EINVAL`, so a consumer
/// cannot resume in the middle of a name.
pub fn dirent_boundary(packed: &[u8], offset: usize) -> bool {
    if offset == packed.len() {
        return true;
    }
    if offset > packed.len() {
        return false;
    }
    let mut index = 0usize;
    while index < packed.len() {
        if index == offset {
            return true;
        }
        let Some(header) = packed.get(index..index + DIRENT_HEADER_LEN) else {
            return false;
        };
        let name_len = usize::from(header[9]);
        let length = (DIRENT_HEADER_LEN + name_len + DIRENT_ALIGN - 1) & !(DIRENT_ALIGN - 1);
        index = match index.checked_add(length) {
            Some(next) if next <= packed.len() => next,
            _ => return false,
        };
    }
    false
}

/// Allocated snapshot bytes shared by every root snapshot in one broker.
#[derive(Clone, Debug, Default)]
pub struct SnapshotBudget {
    used: usize,
}

impl SnapshotBudget {
    /// An empty budget.
    pub const fn new() -> Self {
        Self { used: 0 }
    }

    /// Bytes currently reserved.
    pub const fn used(&self) -> usize {
        self.used
    }

    /// Reserve `len` bytes, or fail without changing the budget.
    pub fn try_reserve(&mut self, len: usize) -> Result<(), Errno> {
        let next = self.used.checked_add(len).ok_or(Errno::ENOMEM)?;
        if next > SNAPSHOT_BUDGET {
            return Err(Errno::E2BIG);
        }
        self.used = next;
        Ok(())
    }

    /// Return a snapshot's bytes.
    pub fn release(&mut self, len: usize) {
        self.used = self.used.saturating_sub(len);
    }
}

/// Normalize an absolute path; the result must equal the input for a mount
/// point or a call that requires a pre-normalized path.
pub fn normalized(path: &str) -> Result<String, Errno> {
    let mut buffer = [0u8; MAX_PATH];
    normalize_absolute(path, &mut buffer)
        .map(|text| text.to_string())
        .map_err(|error| error.errno())
}

/// Whether `scheme` is a non-empty name followed by exactly one trailing colon.
pub fn valid_scheme(scheme: &str) -> bool {
    let Some(name) = scheme.strip_suffix(':') else {
        return false;
    };
    !name.is_empty()
        && name.len() <= 63
        && !name.contains('/')
        && !name.contains('\0')
        && !name.contains(':')
}

/// Parse `/etc/mounts` contents: one `<absolute-path> <scheme>` pair per line.
///
/// Blank lines and lines whose first non-space character is `#` are ignored.
/// Each path must already be normalized; each scheme must be valid.  Duplicate
/// mount points are `EEXIST`.
pub fn parse_mounts(text: &str) -> Result<Vec<(String, String)>, Errno> {
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split_whitespace();
        let path = fields.next().ok_or(Errno::EINVAL)?;
        let scheme = fields.next().ok_or(Errno::EINVAL)?;
        if fields.next().is_some() || normalized(path)? != path || !valid_scheme(scheme) {
            return Err(Errno::EINVAL);
        }
        if !seen.insert(path.to_string()) {
            return Err(Errno::EEXIST);
        }
        result.push((path.to_string(), scheme.to_string()));
    }
    Ok(result)
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;

#[cfg(test)]
#[path = "snapshot_ut.rs"]
mod snapshot_tests;

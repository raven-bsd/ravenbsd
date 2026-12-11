// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure mount table and path routing for `vfsd`.
//!
//! The table matches whole path components only: `/tmp` matches `/tmp/a` and
//! `/tmp` but not `/tmpx`.  Nested mounts are allowed; the longest matching
//! mount wins.  The server receives a path relative to its mount root (the root
//! mount maps `/a` to `a`).
//!
//! This crate is `no_std` + `alloc`, never allocates while resolving a path and
//! never panics on client input.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_proto_fs::{
    DIRENT_ALIGN, DIRENT_HEADER_LEN, DT_DIR, DirEntry, DirEntryHeader, DirEntryIter, MAX_PATH,
    normalize_absolute,
};

/// Maximum number of simultaneous mounts.
pub const MAX_MOUNTS: usize = 32;

/// Default mount table written to `/etc/mounts`.
pub const DEFAULT_MOUNTS: &[(&str, &str)] = &[
    ("/", "initfs:"),
    ("/tmp", "ramfs:"),
    ("/dev/null", "null:"),
    ("/dev/zero", "zero:"),
    ("/dev/random", "rand:"),
];

/// One mounted scheme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// Stable mount id (never reused within one table).
    pub id: u32,
    /// Absolute, normalized mount point.
    pub path: String,
    /// Scheme name including the trailing colon.
    pub scheme: String,
}

/// The mount table.
#[derive(Clone, Debug)]
pub struct MountTable {
    mounts: BTreeMap<u32, Mount>,
    /// Live OFD/anchor leases per mount id.
    leases: BTreeMap<u32, u32>,
    next_id: u32,
}

impl Default for MountTable {
    fn default() -> Self {
        Self::new()
    }
}

impl MountTable {
    /// Create an empty table.
    pub const fn new() -> Self {
        Self {
            mounts: BTreeMap::new(),
            leases: BTreeMap::new(),
            next_id: 1,
        }
    }

    /// Mount `scheme` at `path` and return the stable mount id.
    ///
    /// `path` must be absolute and already normalized.  A duplicate mount point
    /// is `EEXIST`; a full table is `ENOSPC`; a scheme without a non-empty name
    /// and a trailing colon is `EINVAL`.
    pub fn mount(&mut self, path: &str, scheme: &str) -> Result<u32, Errno> {
        if normalized(path)? != path || !valid_scheme(scheme) {
            return Err(Errno::EINVAL);
        }
        if self.mounts.values().any(|mount| mount.path == path) {
            return Err(Errno::EEXIST);
        }
        if self.mounts.len() >= MAX_MOUNTS {
            return Err(Errno::ENOSPC);
        }
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or(Errno::ENFILE)?;
        self.mounts.insert(
            id,
            Mount {
                id,
                path: path.to_string(),
                scheme: scheme.to_string(),
            },
        );
        Ok(id)
    }

    /// Mount the compiled-in defaults; returns the number mounted.
    pub fn mount_defaults(&mut self) -> Result<usize, Errno> {
        for (path, scheme) in DEFAULT_MOUNTS {
            self.mount(path, scheme)?;
        }
        Ok(DEFAULT_MOUNTS.len())
    }

    /// Acquire one lease on `id` (an OFD or a pinned anchor).
    pub fn acquire_lease(&mut self, id: u32) {
        let count = self.leases.entry(id).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// Release one lease on `id`.
    pub fn release_lease(&mut self, id: u32) {
        if let Some(count) = self.leases.get_mut(&id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.leases.remove(&id);
            }
        }
    }

    /// Live leases on `id`.
    pub fn lease_count(&self, id: u32) -> u32 {
        self.leases.get(&id).copied().unwrap_or(0)
    }

    /// Replace the root mount, keeping every non-root mount and its id.
    ///
    /// A pivot is a routing change, not a new table: held descriptors keep the mount id they
    /// resolved under, and only a new mount of `/` receives a fresh id. The caller publishes the
    /// replacement table atomically; the table it was cloned from is left untouched.
    pub fn replace_root(&mut self, scheme: &str) -> Result<u32, Errno> {
        if !valid_scheme(scheme) {
            return Err(Errno::EINVAL);
        }
        let previous = self
            .mounts
            .iter()
            .find_map(|(id, mount)| (mount.path == "/").then_some(*id));
        let previous_leases = previous
            .and_then(|id| self.leases.remove(&id))
            .unwrap_or(0);
        if let Some(id) = previous {
            self.mounts.remove(&id);
        }
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or(Errno::ENFILE)?;
        self.mounts.insert(
            id,
            Mount {
                id,
                path: "/".to_string(),
                scheme: scheme.to_string(),
            },
        );
        if previous_leases != 0 {
            self.leases.insert(id, previous_leases);
        }
        Ok(id)
    }

    /// Unmount `path`.
    ///
    /// `open_files` is the number of files the server knows are open below the
    /// mount; any nonzero value is `EBUSY`.  `/` cannot be removed while another
    /// mount exists.  An unknown mount point is `ENOENT`.
    pub fn umount(&mut self, path: &str, open_files: usize) -> Result<(), Errno> {
        if normalized(path)? != path {
            return Err(Errno::EINVAL);
        }
        let id = self
            .mounts
            .iter()
            .find_map(|(id, mount)| (mount.path == path).then_some(*id))
            .ok_or(Errno::ENOENT)?;
        if path == "/" && self.mounts.len() > 1 {
            return Err(Errno::EBUSY);
        }
        if open_files != 0 || self.lease_count(id) != 0 {
            return Err(Errno::EBUSY);
        }
        self.mounts.remove(&id);
        self.leases.remove(&id);
        Ok(())
    }

    /// Whether two absolute paths resolve to the same mount.
    ///
    /// POSIX operations that cannot cross filesystems (`link`, `rename`) use this before
    /// forwarding a request to a single server.
    pub fn same_mount(&self, left: &str, right: &str) -> Result<bool, Errno> {
        let (left_id, _) = self.resolve(left)?;
        let (right_id, _) = self.resolve(right)?;
        Ok(left_id == right_id)
    }

    /// Resolve an absolute, normalized `path` to `(mount_id, path_in_mount)`.
    ///
    /// The mount with the longest whole-component prefix wins.  The returned
    /// suffix has no leading slash; an exact mount point maps to `""`.
    pub fn resolve<'a>(&self, path: &'a str) -> Result<(u32, &'a str), Errno> {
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

    /// Look up a mount by id.
    pub fn get(&self, id: u32) -> Option<&Mount> {
        self.mounts.get(&id)
    }

    /// Every mount, in id order.
    pub fn mounts(&self) -> impl Iterator<Item = &Mount> {
        self.mounts.values()
    }

    /// Direct child mounts of `path`, sorted by mount point.
    ///
    /// `/` lists `/tmp` but not `/dev/null`; `/tmp` lists `/tmp/x`.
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
                result.push(mount);
            }
        }
        result.sort_by(|left, right| left.path.cmp(&right.path));
        result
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

    /// Number of mounts.
    pub fn len(&self) -> usize {
        self.mounts.len()
    }

    /// Whether the table is empty.
    pub fn is_empty(&self) -> bool {
        self.mounts.is_empty()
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

/// Aggregate budget for immutable merged-directory snapshots.
pub const SNAPSHOT_BUDGET: usize = 8 * 1024 * 1024;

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

#[cfg(test)]
#[path = "snapshot_ut.rs"]
mod snapshot_tests;

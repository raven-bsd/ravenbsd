// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pinned root/cwd directory handles, staged by R03.
//!
//! `Process` has a strict stack-size budget, so the two lease indices live in a per-pid table
//! instead of growing the process object. The entries are handle-table indices, not owned
//! references; the process table owns the handles. The legacy path strings remain authoritative
//! until R05 switches the producers.

use alloc::collections::BTreeMap;

use crate::sync::Mutex;
use raven_abi::types::Handle;

/// The two anchors of one process.
#[derive(Clone, Copy, Debug, Default)]
pub struct PathAnchors {
    /// Pinned chroot directory.
    pub root: Option<Handle>,
    /// Pinned current working directory.
    pub cwd: Option<Handle>,
}

static ANCHORS: Mutex<BTreeMap<u64, PathAnchors>> = Mutex::new(BTreeMap::new());

/// The anchors of `pid`, or the empty set.
pub fn get(pid: u64) -> PathAnchors {
    ANCHORS.lock().get(&pid).copied().unwrap_or_default()
}

/// Replace the root anchor and return the previous handle.
pub fn set_root(pid: u64, handle: Handle) -> Option<Handle> {
    let mut table = ANCHORS.lock();
    let entry = table.entry(pid).or_default();
    entry.root.replace(handle)
}

/// Replace the cwd anchor and return the previous handle.
pub fn set_cwd(pid: u64, handle: Handle) -> Option<Handle> {
    let mut table = ANCHORS.lock();
    let entry = table.entry(pid).or_default();
    entry.cwd.replace(handle)
}

/// Copy the parent's anchors to the forked child (the handle table is copied with the same
/// indices, so the values stay valid).
pub fn inherit(parent: u64, child: u64) {
    let anchors = ANCHORS.lock().get(&parent).copied();
    let mut table = ANCHORS.lock();
    if let Some(anchors) = anchors {
        table.insert(child, anchors);
    } else {
        table.remove(&child);
    }
}

/// Drop the anchors when the process is torn down.
pub fn release(pid: u64) {
    ANCHORS.lock().remove(&pid);
}

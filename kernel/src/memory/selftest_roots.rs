// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Selftest-only root spawning support.
//!
//! The scheduler entry point accepts an opaque [`SelftestRoot`] token rather than a raw root
//! address. The token is constructible only inside this memory selftest module from a live
//! [`RootLease`], and retains that lease until the scheduler first selects the thread and
//! publishes its incoming root.

use alloc::sync::Arc;
use raven_abi::errno::Errno;

use crate::memory::root_lifecycle::{ROOT_LIFECYCLE, RootIncarnation, RootLease};
use crate::sched;
use crate::sched::thread::Thread;

/// Opaque selftest-only root token carrying the admission-time lifetime lease.
pub(crate) struct SelftestRoot {
    lease: RootLease<'static>,
}

impl SelftestRoot {
    fn from_lease(lease: RootLease<'static>) -> Option<Self> {
        if lease.root() == 0
            || !lease.root().is_multiple_of(0x1000)
            || !ROOT_LIFECYCLE.validate_active_binding(lease.root(), lease.incarnation())
        {
            return None;
        }
        Some(Self { lease })
    }

    /// Live root bound by this token.
    pub(crate) fn root(&self) -> u64 {
        self.lease.root()
    }

    /// Registered incarnation bound by this token.
    pub(crate) fn incarnation(&self) -> RootIncarnation {
        self.lease.incarnation()
    }

    /// Consume the token into the lease retained until the thread's first selection.
    pub(crate) fn into_lease(self) -> RootLease<'static> {
        self.lease
    }
}

/// Spawn a pinned kernel selftest thread on a live registered root.
pub(in crate::memory) fn spawn_on_root(
    cpu: usize,
    name: &str,
    entry: fn(),
    root: u64,
    incarnation: RootIncarnation,
) -> Result<Arc<Thread>, Errno> {
    let lease = ROOT_LIFECYCLE
        .lease_root(root, incarnation)
        .ok_or(Errno::EINVAL)?;
    let token = SelftestRoot::from_lease(lease).ok_or(Errno::EINVAL)?;
    sched::spawn_selftest_kernel_on_root(cpu, name, entry, token)
}

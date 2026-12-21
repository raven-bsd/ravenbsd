// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Owner-only mount controls and the request binding that authorizes nested provider calls.
//!
//! A broker that owns a scheme registration creates one control per mounted provider root
//! (`VFS_PATH_CTL/MOUNT_CTL` kind 1). The kernel assigns a boot-unique id. `BIND_OFD` records on
//! the live parent request which provider OFD the operation may reach; `FORWARD` refuses any
//! target that is not that exact OFD. The id, not a scheme spelling or a mount-table row, is the
//! broker-visible identity.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use alloc::sync::Arc;

use raven_abi::errno::Errno;

use super::SchemeFile;

/// Exact provider file selected by the kernel-checked broker OPEN_FINAL.
pub(crate) struct ExecOrigin {
    pub(crate) mount: Arc<MountControl>,
    pub(crate) file: raven_kmem::Shared<SchemeFile>,
    pub(crate) lineage: raven_kmem::Shared<raven_handles::LineageNode>,
}

/// First control id. Zero is reserved as "no mount".
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// One mounted provider instance owned by a broker.
pub struct MountControl {
    /// Boot-unique id written to the caller.
    pub id: u64,
    /// Owning process id.
    pub owner: u64,
    /// Provider root OFD this control is bound to.
    pub target: raven_kmem::Shared<SchemeFile>,
    pub(crate) exec_policy: u32,
    /// Set by `MOUNT_CTL` kind 3; no fresh `BIND_OFD` may use a detached control.
    pub detached: AtomicBool,
}

impl MountControl {
    /// Allocate one control with the next boot-unique id.
    pub fn allocate(
        owner: u64,
        target: raven_kmem::Shared<SchemeFile>,
        exec_policy: u32,
    ) -> Result<Arc<Self>, Errno> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        if id == 0 {
            return Err(Errno::EOVERFLOW);
        }
        Ok(Arc::new(Self {
            id,
            owner,
            target,
            exec_policy,
            detached: AtomicBool::new(false),
        }))
    }

    /// True once the control was detached by a pivot.
    pub fn detached(&self) -> bool {
        self.detached.load(Ordering::Acquire)
    }
}

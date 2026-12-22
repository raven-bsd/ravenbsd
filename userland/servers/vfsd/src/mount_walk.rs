// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! One immutable routing view and the live mount leases used by a provider walk.
//! A lease, not a held table lock, spans provider IPC (NetBSD `vfs_busy`/`vfs_unbusy`).

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use core::cell::RefCell;
use core::ops::Deref;

use raven_abi::errno::Errno;
use raven_proto_fs::OpenFlags;
use raven_scheme::SpinLock;
use raven_vfs_core::{Mount, MountId, MountLease, MountSnapshot, MountTable};

pub(crate) struct MountWalk {
    shared: Arc<SpinLock<MountTable>>,
    view: Arc<MountSnapshot>,
    leases: RefCell<BTreeMap<MountId, MountLease>>,
}

impl MountWalk {
    pub(crate) fn new(shared: Arc<SpinLock<MountTable>>) -> Self {
        let view = shared.lock().snapshot();
        Self {
            shared,
            view,
            leases: RefCell::new(BTreeMap::new()),
        }
    }

    /// Begin the next operation after retiring every lease from the previous one.
    pub(crate) fn refresh(&mut self) {
        self.finish();
        let view = self.shared.lock().snapshot();
        self.view = view;
    }

    /// Release every transient lease on success, error or cancellation.
    pub(crate) fn finish(&mut self) {
        if self.leases.get_mut().is_empty() {
            return;
        }
        let leases = core::mem::take(self.leases.get_mut());
        let mut table = self.shared.lock();
        for lease in leases.into_values() {
            let _ = table.release_lease(lease);
        }
    }

    pub(crate) fn pin(&self, id: MountId) -> Result<(), Errno> {
        let mut leases = self.leases.borrow_mut();
        if leases.contains_key(&id) {
            return Ok(());
        }
        let lease = self.shared.lock().acquire_lease(id)?;
        leases.insert(id, lease);
        Ok(())
    }

    pub(crate) fn get(&self, id: MountId) -> Option<&Mount> {
        self.pin(id).ok()?;
        self.view.get(id)
    }

    /// A pivot detaches the old control even while this walk holds a lease.
    /// BIND_OFD/FORWARD then reject it with EPERM; a racing cache publication
    /// reports ESTALE. Only a fresh read-only lookup can safely start over.
    /// Never replay an operation here or use the legacy walker on denial.
    pub(crate) fn open_error(&self, id: MountId, flags: OpenFlags, error: Errno) -> Errno {
        if matches!(error, Errno::EPERM | Errno::ESTALE)
            && flags.readable()
            && !flags.writable()
            && !flags.create()
            && !flags.truncate()
            && self.leases.borrow().contains_key(&id)
            && self.shared.lock().snapshot().get(id).is_none()
        {
            return Errno::EAGAIN;
        }
        error
    }

    #[cfg(test)]
    pub(crate) fn resolve<'a>(&self, path: &'a str) -> Result<(MountId, &'a str), Errno> {
        let result = self.view.resolve(path)?;
        self.pin(result.0)?;
        Ok(result)
    }
}

impl Deref for MountWalk {
    type Target = MountSnapshot;

    fn deref(&self) -> &Self::Target {
        &self.view
    }
}

impl Drop for MountWalk {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
#[path = "mount_walk_ut.rs"]
mod tests;

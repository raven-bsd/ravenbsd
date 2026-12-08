// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
// RavenBSD: transpiled from freebsd:libexec/rtld-elf/rtld.c @ 133344405f532bd54ff3629a77d4c4e062f01fdb
//
//! `DT_INIT`/`DT_INIT_ARRAY`/`DT_FINI` ordering helpers.
//!
//! The actual indirect calls are in the platform entry glue; the core only produces the order
//! and the addresses, so host tests can prove the order without executing arbitrary code.

use alloc::vec::Vec;

use raven_libc_elf::{
    ObjId, ObjTable, init_order, initorder::InitKind, initorder::init_array_entries,
};

use crate::loadobj::{Loader, MAX_OBJECTS};
use crate::mapper::Platform;

/// The loader lock an application callback must not be called under.
///
/// FreeBSD `rtld-elf/rtld.c::objlist_call_init`/`::objlist_call_fini` drop the binding lock
/// around each init/fini pointer and reacquire it when the function returns.
pub trait CallbackLock {
    /// Acquire the loader lock.
    fn acquire(&self);
    /// Release the loader lock.
    fn release(&self);
}

/// Run `body` with `lock` released, then reacquire it before returning.
///
/// This is the FreeBSD `lock_release`/`wlock_acquire` pair around one application call. The
/// object reference is held by the caller, so the callback may re-enter the loader.
pub fn call_without_lock<L: CallbackLock, R>(lock: &L, body: impl FnOnce() -> R) -> R {
    lock.release();
    let result = body();
    lock.acquire();
    result
}

/// The addresses of one object's initialisers and finalisers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InitAddresses {
    /// `DT_INIT`.
    pub init: u64,
    /// `DT_INIT_ARRAY` address and count.
    pub init_array: (u64, u64),
    /// `DT_FINI`.
    pub fini: u64,
    /// `DT_FINI_ARRAY` address and count.
    pub fini_array: (u64, u64),
    /// `DT_PREINIT_ARRAY` address and count.
    pub preinit_array: (u64, u64),
}

impl<P: Platform, M: raven_libc_elf::MemView, A: raven_libc_elf::RelocApplier> Loader<P, M, A> {
    /// The initialiser addresses of one object.
    #[must_use]
    pub fn init_addresses(&self, id: ObjId) -> Option<InitAddresses> {
        let view = &self.object(id)?.view;
        Some(InitAddresses {
            init: view.init,
            init_array: view.init_array,
            fini: view.fini,
            fini_array: view.fini_array,
            preinit_array: view.preinit_array,
        })
    }

    /// The addresses of one object's initialisers: `DT_INIT`, then `DT_INIT_ARRAY` in file
    /// order (FreeBSD `objlist_call_init`).
    #[must_use]
    pub fn init_calls(&self, id: ObjId) -> Vec<u64> {
        let Some(object) = self.object(id) else {
            return Vec::new();
        };
        let mut calls = Vec::new();
        if object.view.init != 0 {
            calls.push(object.view.init);
        }
        if let Ok(entries) = init_array_entries(&object.view, &self.mem, InitKind::Init) {
            calls.extend(entries);
        }
        calls
    }

    /// The addresses of one object's finalisers: `DT_FINI_ARRAY` backwards, then `DT_FINI`
    /// (FreeBSD `objlist_call_fini`).
    #[must_use]
    pub fn fini_calls(&self, id: ObjId) -> Vec<u64> {
        let Some(object) = self.object(id) else {
            return Vec::new();
        };
        let mut calls = Vec::new();
        if let Ok(entries) = init_array_entries(&object.view, &self.mem, InitKind::Fini) {
            for entry in entries.iter().rev() {
                calls.push(*entry);
            }
        }
        if object.view.fini != 0 {
            calls.push(object.view.fini);
        }
        calls
    }

    /// Mark one object's initialisers as started; FreeBSD sets `init_done` before the call so a
    /// recursive `dlopen` cannot run them twice.
    pub fn mark_init_done(&mut self, id: ObjId) {
        if let Some(object) = self.object_mut(id) {
            object.init_done = true;
        }
    }

    /// Mark one object's finalisers as started, preventing recursive invocation.
    pub fn mark_fini_done(&mut self, id: ObjId) {
        if let Some(object) = self.object_mut(id) {
            object.fini_done = true;
        }
    }

    /// Run `DT_INIT`, then `DT_INIT_ARRAY` in file order, when an object is loaded.
    pub fn run_init(&mut self, id: ObjId) -> bool {
        if self.object(id).is_none() {
            return false;
        }
        let calls = self.init_calls(id);
        self.mark_init_done(id);
        for address in calls {
            if let Ok(address) = usize::try_from(address) {
                self.platform.call_function(address);
            }
        }
        true
    }

    /// Run `DT_FINI_ARRAY` backwards, then the legacy `DT_FINI`, before an object unloads.
    pub fn run_fini(&mut self, id: ObjId) -> bool {
        if self.object(id).is_none() {
            return false;
        }
        let calls = self.fini_calls(id);
        self.mark_fini_done(id);
        for address in calls {
            if let Ok(address) = usize::try_from(address) {
                self.platform.call_function(address);
            }
        }
        true
    }

    /// The dependency-first initialiser order for a runtime `dlopen` of `root`.
    ///
    /// FreeBSD `initlist_for_loaded_obj` orders every newly loaded object so each dependency
    /// initialises before its dependent; `objlist_call_init` then skips objects already
    /// initialised.
    #[must_use]
    pub fn dlopen_init_order(&self, root: ObjId) -> [Option<ObjId>; MAX_OBJECTS] {
        let table = self.table();
        let deps = |id: ObjId| table.deps(id).to_vec();
        let order = init_order(&[root], &deps);
        let mut out = [None; MAX_OBJECTS];
        let mut position = 0usize;
        for id in order {
            if self.object(id).is_some_and(|object| !object.init_done)
                && let Some(slot) = out.get_mut(position)
            {
                *slot = Some(id);
                position = position.saturating_add(1);
            }
        }
        out
    }

    /// The dependency-first initialisation order of the initial objects.
    #[must_use]
    pub fn initial_order(&self) -> [Option<ObjId>; MAX_OBJECTS] {
        let roots = [self.scope.main];
        let table = self.table();
        let deps = |id: ObjId| table.deps(id).to_vec();
        let order = init_order(&roots, &deps);
        let mut out = [None; MAX_OBJECTS];
        for (index, id) in order.iter().take(MAX_OBJECTS).enumerate() {
            out[index] = Some(*id);
        }
        out
    }
}

#[cfg(test)]
#[path = "initfini_ut.rs"]
mod tests;

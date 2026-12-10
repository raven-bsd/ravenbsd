// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
// RavenBSD: transpiled from freebsd:libexec/rtld-elf/rtld.c @ 133344405f532bd54ff3629a77d4c4e062f01fdb
//
//! Reference counting and object unloading.

use alloc::vec::Vec;

use raven_libc_elf::{ObjId, ObjTable, init_order};

use crate::loadobj::Loader;
use crate::mapper::Platform;

impl<P: Platform, M: raven_libc_elf::MemView, A: raven_libc_elf::RelocApplier> Loader<P, M, A> {
    /// The number of open `dlopen` handles for `id` (FreeBSD `Obj_Entry::dl_refcount`).
    #[must_use]
    pub fn dl_refcount(&self, id: ObjId) -> u32 {
        usize::try_from(id.0)
            .ok()
            .and_then(|index| self.dl_refs.get(index))
            .copied()
            .unwrap_or(0)
    }

    /// Add one open `dlopen` handle for `id`.
    pub fn add_dl_ref(&mut self, id: ObjId) {
        if let Ok(index) = usize::try_from(id.0)
            && let Some(references) = self.dl_refs.get_mut(index)
        {
            *references = references.saturating_add(1);
        }
    }

    /// Drop one open `dlopen` handle for `id`; an absent handle stays zero.
    pub fn drop_dl_ref(&mut self, id: ObjId) {
        if let Ok(index) = usize::try_from(id.0)
            && let Some(references) = self.dl_refs.get_mut(index)
        {
            *references = references.saturating_sub(1);
        }
    }

    /// Clear every open handle recorded for `id` when the object leaves the table.
    pub fn clear_dl_refs(&mut self, id: ObjId) {
        if let Ok(index) = usize::try_from(id.0)
            && let Some(references) = self.dl_refs.get_mut(index)
        {
            *references = 0;
        }
    }

    /// The root's dependency closure in initialisation order, dependencies first.
    ///
    /// FreeBSD `init_dag` walks the root's `dagmembers` in breadth order; the depth-first
    /// ordering in `raven-libc-elf::init_order` keeps the same dependency-before-dependent
    /// property and breaks a cycle at the back edge.
    #[must_use]
    pub fn dag_order(&self, root: ObjId) -> Vec<ObjId> {
        let table = self.table();
        let deps = |id: ObjId| table.deps(id).to_vec();
        init_order(&[root], &deps)
    }

    /// Increment the reference count of every object in `root`'s dependency closure
    /// (FreeBSD `ref_dag`).
    pub fn ref_dag(&mut self, root: ObjId) {
        for id in self.dag_order(root) {
            if let Some(object) = self.object_mut(id) {
                object.refcount = object.refcount.saturating_add(1);
            }
        }
    }

    /// Decrement the reference count of every object in `root`'s dependency closure
    /// (FreeBSD `unref_dag`).
    pub fn unref_dag(&mut self, root: ObjId) {
        for id in self.dag_order(root) {
            if let Some(object) = self.object_mut(id)
                && object.refcount > 0
            {
                object.refcount = object.refcount.saturating_sub(1);
            }
        }
    }

    /// Whether `id` can leave the table now.
    fn unloadable(&self, id: ObjId) -> bool {
        self.object(id).is_some_and(|object| {
            object.refcount == 0
                && object.holdcount == 0
                && !object.nodelete
                && !object.has_tls()
                && !object.main
        })
    }

    /// Whether a live dependent still needs `id`.
    ///
    /// A dependent that is itself unloadable will be reclaimed before `id` in the
    /// dependents-first walk; only a retained object (held, NODELETE, static TLS, main or still
    /// referenced) keeps the dependency resident.
    fn has_live_dependent(&self, id: ObjId) -> bool {
        for (index, slot) in self.objects.iter().enumerate() {
            let Some(object) = slot else {
                continue;
            };
            if !object.deps[..object.dep_count].contains(&id) {
                continue;
            }
            let Ok(index) = u32::try_from(index) else {
                continue;
            };
            if !self.unloadable(ObjId(index)) {
                return true;
            }
        }
        false
    }

    /// Unload every unreferenced object in `root`'s closure, dependents first
    /// (FreeBSD `unload_object` over the root DAG).
    ///
    /// Returns the number of removed objects. A dependency stays while a retained dependent
    /// still refers to it, so a held, NODELETE or static-TLS object keeps its closure mapped.
    pub fn unload_dag(&mut self, root: ObjId) -> usize {
        let mut removed = 0usize;
        let mut order = self.dag_order(root);
        order.reverse();
        for id in order {
            if !self.unloadable(id) || self.has_live_dependent(id) {
                continue;
            }
            if self.unload_object(id) {
                removed = removed.saturating_add(1);
            }
        }
        removed
    }

    /// Unload an object when it is unreferenced; static-TLS and NODELETE objects stay.
    pub fn unload_object(&mut self, id: ObjId) -> bool {
        let Some(object) = self.object(id) else {
            return false;
        };
        if object.refcount != 0 || object.holdcount != 0 || object.nodelete || object.has_tls() {
            return false;
        }
        let base = object.mapped.base;
        let span = object.mapped.span;
        if self
            .object_mut(id)
            .is_some_and(|object| object.refcount == 0 && object.holdcount == 0)
        {
            if let Some(index) = usize::try_from(id.0).ok()
                && let Some(slot) = self.objects.get_mut(index)
            {
                *slot = None;
                if let Some(references) = self.dl_refs.get_mut(index) {
                    *references = 0;
                }
                self.count = self.count.saturating_sub(1);
                self.subs = self.subs.saturating_add(1);
            }
            // FreeBSD `unlink_object`: remove the scope, DAG and link-map references.
            self.forget_object(id);
            let _ = self.platform.release(base, span);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
#[path = "unload_ut.rs"]
mod tests;

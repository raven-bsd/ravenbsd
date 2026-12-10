// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
// RavenBSD: transpiled from freebsd:libexec/rtld-elf/rtld.c @ 133344405f532bd54ff3629a77d4c4e062f01fdb
//
//! `dlopen`/`dlsym`/`dlclose`/`dladdr` logic over the loaded-object table.

use core::sync::atomic::{AtomicU32, Ordering};

use raven_libc_elf::{
    IfuncArg, ObjId, SymHit, SymLook, lookup::lookup_obj, scope::symlook_default,
    scope::symlook_needed,
};

use crate::loadobj::{LoadError, Loader, MAX_OBJECTS, Name};
use crate::mapper::Platform;
use crate::rdebug::{LinkMap, LinkRecord};
use crate::search;
use crate::table::RtldTable;

/// `RTLD_LAZY` (accepted, but the loader always binds now).
pub const RTLD_LAZY: i32 = 0x1;
/// `RTLD_NOW`.
pub const RTLD_NOW: i32 = 0x2;
/// `RTLD_GLOBAL`.
pub const RTLD_GLOBAL: i32 = 0x100;
/// `RTLD_LOCAL`.
pub const RTLD_LOCAL: i32 = 0;
/// `RTLD_NOLOAD`.
pub const RTLD_NOLOAD: i32 = 0x4;
/// `RTLD_NODELETE`.
pub const RTLD_NODELETE: i32 = 0x1000;
/// `RTLD_DI_LINKMAP`.
pub const RTLD_DI_LINKMAP: i32 = 2;

/// The `RTLD_DEFAULT` pseudo-handle.
pub const RTLD_DEFAULT: ObjId = ObjId(u32::MAX - 2);
/// The `RTLD_NEXT` pseudo-handle.
pub const RTLD_NEXT: ObjId = ObjId(u32::MAX - 1);

/// The AArch64 `TLSDESC` descriptor table size (the loader's reloc descriptor budget).
pub const MAX_TLS_DESCRIPTORS: usize = 64;

/// No object owns this descriptor slot.
const NO_TLS_DESC_OWNER: u32 = u32::MAX;

/// The calling thread's TLS base.
///
/// The target reads the live thread pointer; a host build has no loader-managed static TLS
/// block, so zero is its base. [`resolve_tls_address`] takes the pointer explicitly so the
/// target formula is testable without a live thread.
fn thread_pointer() -> usize {
    #[cfg(target_os = "none")]
    {
        crate::raw::exports::thread_pointer()
    }
    #[cfg(not(target_os = "none"))]
    {
        0
    }
}

/// The address a TLS definition has in one thread.
///
/// `module_offset` is the static `TPOFF` base the loader assigned to the defining object and
/// `sym_value` is the symbol's offset inside that module. The result is the `TPOFF64` relocation
/// value added to `thread_pointer`, the same formula [`crate::tls::desc_argument`] uses.
pub(crate) fn resolve_tls_address(
    thread_pointer: usize,
    arch: raven_libc_elf::Arch,
    sym_value: u64,
    module_offset: usize,
) -> Option<usize> {
    let offset = i64::try_from(module_offset).ok()?;
    let relative = crate::tls::desc_argument(arch, sym_value, 0, offset);
    Some(thread_pointer.wrapping_add(usize::try_from(relative).ok()?))
}

/// Descriptor ownership, indexed by the `TLSDESC` slot.
///
/// The loader fills the descriptor words in `raw::memview`; this ledger records which object the
/// slot belongs to so a failed load or an unload returns it. FreeBSD `reloc_tlsdesc_alloc`
/// couples the descriptor to the relocated object's mapping lifetime, so a retained object (TLS
/// or `RTLD_NODELETE`) keeps its slots until it actually leaves the object table.
///
/// This is a value type, not a static: the loader self-relocates before the modules listed in
/// `main_flow_ut` may own pointer statics. The target instance lives in `raw::memview`.
pub struct TlsDescLedger {
    owners: [AtomicU32; MAX_TLS_DESCRIPTORS],
}

impl TlsDescLedger {
    /// An empty ledger.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            owners: [const { AtomicU32::new(NO_TLS_DESC_OWNER) }; MAX_TLS_DESCRIPTORS],
        }
    }

    /// Reserve one descriptor slot for `id`.
    ///
    /// Returns `None` when the 64-entry budget is exhausted; the relocation then fails instead
    /// of consuming a slot another object owns.
    pub fn reserve(&self, id: ObjId) -> Option<usize> {
        for (index, owner) in self.owners.iter().enumerate() {
            if owner
                .compare_exchange(NO_TLS_DESC_OWNER, id.0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(index);
            }
        }
        None
    }

    /// Return every descriptor slot owned by `id`.
    pub fn release(&self, id: ObjId) {
        for owner in &self.owners {
            let _ = owner.compare_exchange(
                id.0,
                NO_TLS_DESC_OWNER,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    /// Return every descriptor slot whose owner is not in the live-object mask.
    pub fn release_not_in(&self, live: u64) {
        for owner in &self.owners {
            let value = owner.load(Ordering::Acquire);
            if value == NO_TLS_DESC_OWNER {
                continue;
            }
            let live_bit = 1u64.checked_shl(value).unwrap_or(0);
            if live_bit == 0 || live & live_bit == 0 {
                let _ = owner.compare_exchange(
                    value,
                    NO_TLS_DESC_OWNER,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
    }
}

impl Default for TlsDescLedger {
    fn default() -> Self {
        Self::new()
    }
}

/// The ledger that owns this build's descriptor slots.
///
/// The target ledger lives in `raw::memview` because this module is reachable before the loader
/// self-relocates. A host test has no live descriptor table, so the test module owns one to
/// observe the lifetime decisions made here.
fn tls_desc_ledger() -> Option<&'static TlsDescLedger> {
    #[cfg(target_os = "none")]
    {
        Some(crate::raw::memview::tls_desc_ledger())
    }
    #[cfg(all(test, not(target_os = "none")))]
    {
        Some(tests::test_tls_desc_ledger())
    }
    #[cfg(all(not(test), not(target_os = "none")))]
    {
        None
    }
}

/// Return every descriptor slot owned by `id` in the live loader.
pub fn release_tls_desc(id: ObjId) {
    if let Some(ledger) = tls_desc_ledger() {
        ledger.release(id);
    }
}

/// Return every descriptor slot whose owner is not in the live-object mask.
pub fn release_tls_desc_not_in(live: u64) {
    if let Some(ledger) = tls_desc_ledger() {
        ledger.release_not_in(live);
    }
}

/// The result of a runtime `dlopen`: the handle and the newly loaded objects whose
/// initialisers must run, dependency first, after the loader lock is released.
#[derive(Clone, Copy, Debug)]
pub struct DlopenOutcome {
    /// The loaded object.
    pub id: ObjId,
    /// The `dlopen_init_order` list; empty for an already-loaded object.
    pub init: [Option<ObjId>; MAX_OBJECTS],
}

/// The reference-count decision for one `dlclose`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DlclosePlan {
    /// The closed handle.
    pub id: ObjId,
    /// The finalisers must run for the closed root.
    pub run_fini: bool,
    /// The DAG reference is being dropped and its unreferenced members may unload.
    pub unload: bool,
    /// The last reference is gone; its TLS descriptors can be retired.
    pub retire_tls: bool,
    /// The doomed DAG members in finalisation order (dependents first).
    pub fini: [Option<ObjId>; MAX_OBJECTS],
}

impl<P: Platform, M: raven_libc_elf::MemView, A: raven_libc_elf::RelocApplier> Loader<P, M, A> {
    /// Open a library by name; `None` means the global handle.
    ///
    /// The initialisers are not run here: the caller releases the loader lock and invokes
    /// [`Self::init_calls`] for the ids in [`DlopenOutcome::init`] (FreeBSD `dlopen_object`
    /// builds the init list, `objlist_call_init` calls it outside the binding lock).
    pub fn dlopen(&mut self, name: &[u8], flags: i32) -> Result<ObjId, LoadError> {
        self.dlopen_new(name, flags).map(|outcome| outcome.id)
    }

    /// Open the main program (`dlopen(NULL, ...)`).
    ///
    /// FreeBSD `dlopen_object`: a NULL name selects `obj_main`, takes a reference and returns it
    /// through the normal handle path. The main object is already initialised and relocated, so
    /// there is no initialiser list.
    pub fn dlopen_main(&mut self, flags: i32) -> Result<DlopenOutcome, LoadError> {
        let id = self.scope.main;
        if self.object(id).is_none() {
            self.error.set(format_args!("dlopen: main object missing"));
            return Err(LoadError::NotFound);
        }
        if let Some(object) = self.object_mut(id) {
            object.dl_open = true;
            if flags & RTLD_NODELETE != 0 {
                object.nodelete = true;
            }
        }
        self.add_dl_ref(id);
        self.ref_dag(id);
        if flags & RTLD_GLOBAL != 0 && !self.scope.global.contains(&id) {
            self.scope.global.push(id);
        }
        self.add_dl_open_dag(id);
        self.error.clear();
        Ok(DlopenOutcome {
            id,
            init: [None; MAX_OBJECTS],
        })
    }

    /// Open a library and return the dependency-first initialiser list.
    pub fn dlopen_new(&mut self, name: &[u8], flags: i32) -> Result<DlopenOutcome, LoadError> {
        let canonical = search::canonical(name);
        if let Some(id) = self.by_name(name).or_else(|| self.by_name(canonical)) {
            if flags & RTLD_NOLOAD == 0 {
                // A published object must never be returned partially relocated. Raven only
                // publishes after a complete load, so this is the revalidation guard.
                if self.object(id).is_some_and(|object| !object.relocated)
                    && let Err(error) = self.relocate_all()
                {
                    self.error
                        .set(format_args!("dlopen: cannot relocate object"));
                    return Err(error);
                }
            }
            if let Some(object) = self.object_mut(id) {
                object.dl_open = true;
                if flags & RTLD_NODELETE != 0 {
                    object.nodelete = true;
                }
            }
            // FreeBSD `dlopen_object` takes the DAG reference for an already-loaded object
            // whether or not `RTLD_NOLOAD` selected it.
            self.add_dl_ref(id);
            self.ref_dag(id);
            if flags & RTLD_GLOBAL != 0 && !self.scope.global.contains(&id) {
                self.scope.global.push(id);
            }
            self.add_dl_open_dag(id);
            // FreeBSD `dlopen_object`: an already loaded object that never ran its initialisers
            // (for example one loaded as a dependency while startup initialisation was deferred)
            // gets the dependency-first init list on this open.
            let init = if self.object(id).is_some_and(|object| !object.init_done) {
                self.dlopen_init_order(id)
            } else {
                [None; MAX_OBJECTS]
            };
            self.error.clear();
            return Ok(DlopenOutcome { id, init });
        }
        if flags & RTLD_NOLOAD != 0 {
            self.error.set(format_args!("dlopen: object not loaded"));
            return Err(LoadError::NotFound);
        }
        let path = match self.find_library_for(name, Some(self.scope.main))? {
            Some(path) => path,
            None => {
                self.error
                    .set(format_args!("dlopen: shared object not found"));
                return Err(LoadError::NotFound);
            }
        };
        // FreeBSD `dlopen_cleanup`: a failure after the first insert unwinds every object this
        // call loaded; the pre-existing table is untouched.
        let before = self.live_mask();
        let tls_before = self.tls.count;
        let id = match self.load_object(path.as_bytes(), name) {
            Ok(id) => id,
            Err(error) => {
                self.error.set(format_args!(
                    "dlopen: {}: {}",
                    core::str::from_utf8(name).unwrap_or("?"),
                    error.text()
                ));
                self.rollback_dlopen(before, tls_before);
                return Err(error);
            }
        };
        if let Err(error) = self.load_needed_objects(id) {
            self.error.set(format_args!(
                "dlopen: {}: {}",
                core::str::from_utf8(name).unwrap_or("?"),
                error.text()
            ));
            self.rollback_dlopen(before, tls_before);
            return Err(error);
        }
        // The closure is loaded; every member must see this root as one of its `dlopen` DAGs
        // before the relocations run (FreeBSD `rtld-elf` `obj->dldags`).
        self.add_dl_open_dag(id);
        // Assign the new object's static TLS block before its relocations run; a `TLSDESC`
        // or `TPOFF64` in the object needs the offset in the applier now.
        if let Err(error) = self.assign_tls_offsets() {
            self.error.set(format_args!("dlopen: TLS layout failed"));
            self.unref_dag(id);
            self.rollback_dlopen(before, tls_before);
            return Err(error);
        }
        if let Err(error) = self.init_static_tls(id) {
            self.error.set(format_args!("dlopen: TLS init failed"));
            self.unref_dag(id);
            self.rollback_dlopen(before, tls_before);
            return Err(error);
        }
        if let Some(object) = self.object_mut(id) {
            object.dl_open = true;
            if flags & RTLD_NODELETE != 0 {
                object.nodelete = true;
            }
        }
        self.add_dl_ref(id);
        if flags & RTLD_GLOBAL != 0 && !self.scope.global.contains(&id) {
            self.scope.global.push(id);
        }
        self.register_linkmap(id);
        if let Err(error) = self.relocate_all() {
            self.error
                .set(format_args!("dlopen: cannot relocate object"));
            self.clear_dl_refs(id);
            self.unref_dag(id);
            self.rollback_dlopen(before, tls_before);
            return Err(error);
        }
        // FreeBSD `initlist_for_loaded_obj`: only newly loaded objects, dependencies first.
        let init = self.dlopen_init_order(id);
        self.error.clear();
        Ok(DlopenOutcome { id, init })
    }

    /// Undo a failed runtime load: drop the new table entries, scopes, link map rows, TLS
    /// modules and mappings.
    fn rollback_dlopen(&mut self, before: u64, tls_before: usize) {
        self.rollback_loaded(before);
        self.tls.rollback_to(tls_before);
        release_tls_desc_not_in(before);
    }

    /// Resolve one request through the handle's search order.
    fn lookup_symbol(
        &mut self,
        handle: Option<ObjId>,
        caller: usize,
        request: &SymLook<'_>,
    ) -> Option<SymHit> {
        if handle == Some(RTLD_NEXT) {
            let caller_id = self.dladdr(caller).unwrap_or(self.scope.main);
            let start = usize::try_from(caller_id.0).ok()?.saturating_add(1);
            for index in start..MAX_OBJECTS {
                let Some(object) = self.objects.get(index).and_then(|slot| slot.as_ref()) else {
                    continue;
                };
                let Ok(id) = u32::try_from(index) else {
                    continue;
                };
                if let Ok(Some(hit)) = lookup_obj(ObjId(id), &object.view, &self.mem, request) {
                    return Some(hit);
                }
            }
            None
        } else if handle.is_none() || handle == Some(RTLD_DEFAULT) {
            let table = self.table();
            let refobj = self.scope.main;
            symlook_default(&table, &self.mem, &self.scope, request, refobj, true)
                .ok()
                .flatten()
        } else {
            let table = self.table();
            let id = handle?;
            symlook_needed(&table, &self.mem, id, request, &mut [].to_vec())
                .ok()
                .flatten()
        }
    }

    /// The caller-visible address of a resolved definition.
    ///
    /// An IFUNC definition's `value` is its resolver; the caller gets the resolver's result. A
    /// TLS definition's `value` is a module offset; the caller gets the address in the calling
    /// thread's static block. FreeBSD `do_dlsym` calls the resolver; glibc `_dl_tls_symaddr`
    /// returns `__tls_get_addr({module, st_value})` for a TLS symbol, which for Raven's assigned
    /// static block is the thread pointer plus the module's `TPOFF`.
    fn symbol_address(&mut self, hit: &SymHit) -> Option<usize> {
        if hit.is_ifunc {
            let address = self
                .applier
                .call_ifunc(
                    hit.value,
                    &IfuncArg {
                        hwcap: 0,
                        hwcap2: 0,
                    },
                )
                .ok()?;
            return usize::try_from(address).ok();
        }
        if hit.is_tls {
            let object = self.object(hit.obj)?;
            return resolve_tls_address(
                thread_pointer(),
                self.arch,
                hit.sym.value,
                object.tls_offset,
            );
        }
        usize::try_from(hit.value).ok()
    }

    /// Resolve `name` in `handle`; `caller` is the return address for `RTLD_NEXT`.
    pub fn dlsym(&mut self, handle: Option<ObjId>, name: &[u8], caller: usize) -> Option<usize> {
        if let Some(id) = handle
            && id != RTLD_NEXT
            && id != RTLD_DEFAULT
            && self
                .object(id)
                .is_none_or(|object| object.dl_open && self.dl_refcount(id) == 0)
        {
            self.error.set(format_args!("dlsym: invalid handle"));
            return None;
        }
        let request = SymLook::new(name);
        let hit = self.lookup_symbol(handle, caller, &request);
        match hit.and_then(|hit| self.symbol_address(&hit)) {
            Some(value) => {
                self.error.clear();
                Some(value)
            }
            None => {
                if self.error.as_bytes().is_empty() {
                    self.error.set(format_args!("dlsym: symbol not found"));
                }
                None
            }
        }
    }

    /// Resolve an exact version.
    pub fn dlvsym(&mut self, handle: Option<ObjId>, name: &[u8], version: &[u8]) -> Option<usize> {
        let request = SymLook::new(name).with_version(raven_libc_elf::lookup::VerRef {
            name: version,
            hash: raven_libc_elf::hash::elf_hash(version),
            weak: false,
            file: None,
        });
        let table = self.table();
        let id = match handle {
            None | Some(RTLD_DEFAULT) => self.scope.main,
            Some(id) => id,
        };
        let hit = symlook_needed(&table, &self.mem, id, &request, &mut [].to_vec())
            .ok()
            .flatten();
        match hit.and_then(|hit| self.symbol_address(&hit)) {
            Some(value) => {
                self.error.clear();
                Some(value)
            }
            None => {
                self.error.set(format_args!("dlvsym: version not found"));
                None
            }
        }
    }

    /// Drop one reference and decide whether the finalisers and unload are due.
    ///
    /// The caller runs [`Self::fini_calls`] outside the loader lock, then calls
    /// [`Self::dlclose_finish`] (FreeBSD `dlclose`/`objlist_call_fini`/`unload_object`).
    pub fn dlclose_prepare(&mut self, id: ObjId) -> Option<DlclosePlan> {
        if self.object(id).is_none() {
            self.error.set(format_args!("dlclose: invalid handle"));
            return None;
        }
        let is_main = self.object(id).is_some_and(|object| object.main);
        // A TLS or `RTLD_NODELETE` object stays mapped after its last direct handle closes, so
        // its relocated descriptors must keep pointing at its own slot (FreeBSD couples the
        // `TLSDESC` data to the object mapping lifetime).
        let retained = self
            .object(id)
            .is_some_and(|object| object.nodelete || object.has_tls());
        self.drop_dl_ref(id);
        let closed = self.dl_refcount(id) == 0;
        let reference_count = self.object(id)?.refcount;
        // The main program is owned by the process; a `dlclose` of a `dlopen(NULL)` handle
        // only drops the reference, as FreeBSD never unloads `obj_main`. A raw-loaded object
        // that never took a reference (test/entry glue) is still released on its close.
        let doomed = closed && !is_main && reference_count <= 1;
        let retire_tls = closed && !is_main && !retained;
        let mut fini = [None; MAX_OBJECTS];
        if doomed {
            let mut order = self.dag_order(id);
            order.reverse();
            let mut position = 0usize;
            for member in order {
                let doomed_member = self.object(member).is_some_and(|object| {
                    object.refcount <= 1 && !object.main && !object.nodelete && !object.fini_done
                });
                if doomed_member && let Some(slot) = fini.get_mut(position) {
                    *slot = Some(member);
                    position = position.saturating_add(1);
                }
            }
        }
        let run_fini = fini.iter().flatten().any(|member| *member == id);
        Some(DlclosePlan {
            id,
            run_fini,
            unload: doomed,
            retire_tls,
            fini,
        })
    }

    /// Complete a `dlclose` after its finalisers returned.
    ///
    /// Descriptor slots are returned only after the objects have left the table. A close that a
    /// hold, a live dependent, `RTLD_NODELETE` or static TLS keeps mapped therefore leaves the
    /// relocated descriptors intact; the dependent-first unload returns the slots of every
    /// object this close actually removed.
    pub fn dlclose_finish(&mut self, plan: DlclosePlan) {
        self.unref_dag(plan.id);
        if plan.unload {
            let _ = self.unload_dag(plan.id);
        }
        if plan.retire_tls {
            release_tls_desc_not_in(self.live_mask());
        }
    }

    /// Close a handle; returns 0 on success.
    pub fn dlclose(&mut self, id: ObjId) -> i32 {
        let Some(plan) = self.dlclose_prepare(id) else {
            return -1;
        };
        for member in plan.fini.into_iter().flatten() {
            let _ = self.run_fini(member);
        }
        self.dlclose_finish(plan);
        self.error.clear();
        0
    }

    /// Install the `RtldTable` into the shell's `__rl_dl_install`, exactly once.
    pub fn install_table(&mut self, table: &RtldTable) -> bool {
        if self.table_address != 0 {
            return false;
        }
        let Some(address) = self.dlsym(None, b"__rl_dl_install", 0) else {
            return false;
        };
        if self.platform.install_rtld_table(address, table) {
            self.table_address = table as *const RtldTable as u64;
            true
        } else {
            false
        }
    }

    /// Install the loader's lazy TLS resolver into libc's `__raven_tls_set_get_addr`.
    ///
    /// libc exports `__tls_get_addr` for `-Wl,-z,defs`, and that copy wins the main-DAG
    /// lookup over the loader's strong definition. The hook makes the libc copy forward to
    /// this loader's per-thread lazy allocator instead of libc's executable-only DTV.
    pub fn install_tls_resolver(&mut self, resolver: usize) -> bool {
        let Some(address) = self.dlsym(None, b"__raven_tls_set_get_addr", 0) else {
            return false;
        };
        self.platform.install_tls_resolver(address, resolver)
    }

    /// The last error, returned once.
    pub fn dlerror(&mut self) -> Option<&[u8]> {
        self.error.take_once()
    }

    /// Rebuild the public link-map records from the live object table.
    ///
    /// FreeBSD keeps the `struct link_map` inside each `Obj_Entry`; Raven's fixed table is the
    /// same list, rebuilt from the object records so `l_name`, `l_addr`, `l_ld` and the live
    /// neighbours are current at the `dlinfo` call.
    pub fn sync_linkmap(&mut self) {
        let mut records = [LinkRecord::default(); MAX_OBJECTS];
        let mut count = 0usize;
        for index in 0..MAX_OBJECTS {
            let Ok(index) = u32::try_from(index) else {
                continue;
            };
            let id = ObjId(index);
            let Some(object) = self.object(id) else {
                continue;
            };
            let name_index = usize::from(object.name_count > 1);
            if let Some(record) = records.get_mut(count) {
                *record = LinkRecord {
                    id: id.0,
                    addr: object.mapped.base,
                    ld: object.view.dynamic,
                    name: object
                        .names
                        .get(name_index)
                        .map_or(core::ptr::null(), Name::as_c_ptr) as u64,
                };
            }
            count = count.saturating_add(1);
        }
        self.linkmap.sync(&records[..count]);
    }

    /// The live public `link_map` for `id`, or `None` for an invalid/closed handle.
    pub fn linkmap_for(&mut self, id: ObjId) -> Option<*mut LinkMap> {
        let object = self.object(id)?;
        if object.dl_open && self.dl_refcount(id) == 0 {
            return None;
        }
        self.sync_linkmap();
        self.linkmap.find(id)
    }

    /// Find the object that contains `address`.
    #[must_use]
    pub fn dladdr(&self, address: usize) -> Option<ObjId> {
        for index in 0..MAX_OBJECTS {
            let id = ObjId(u32::try_from(index).ok()?);
            if let Some(object) = self.object(id) {
                let base = usize::try_from(object.mapped.base).ok()?;
                let end = base.checked_add(usize::try_from(object.mapped.span).ok()?)?;
                if address >= base && address < end {
                    return Some(id);
                }
            }
        }
        None
    }

    /// Walk the `dl_iterate_phdr` order; the callback returns `false` to stop.
    pub fn iterate_phdr<F: FnMut(ObjId) -> bool>(&self, mut callback: F) -> usize {
        let ids = self.iterate_ids();
        let mut visited = 0usize;
        for id in ids.into_iter().flatten() {
            visited = visited.saturating_add(1);
            if !callback(id) {
                break;
            }
        }
        visited
    }

    /// The `dl_iterate_phdr` object order: main first, then load order.
    #[must_use]
    pub fn iterate_ids(&self) -> [Option<ObjId>; crate::loadobj::MAX_OBJECTS] {
        let mut out = [None; crate::loadobj::MAX_OBJECTS];
        let mut position = 0usize;
        if let Some(main) = Some(self.scope.main)
            && self.object(main).is_some()
        {
            out[position] = Some(main);
            position = position.saturating_add(1);
        }
        for index in 0..crate::loadobj::MAX_OBJECTS {
            let Ok(index) = u32::try_from(index) else {
                continue;
            };
            let id = ObjId(index);
            if Some(id) != Some(self.scope.main)
                && Some(id) != self.scope.rtld
                && self.object(id).is_some()
                && position < out.len()
            {
                out[position] = Some(id);
                position = position.saturating_add(1);
            }
        }
        out
    }
}

/// The name-copy helper used by the shell when it materialises `dlpi_name`.
#[must_use]
pub fn name_of(loader_name: Name) -> &'static [u8] {
    let _ = loader_name;
    &[]
}

#[cfg(test)]
#[path = "dlfcn_ut.rs"]
mod tests;

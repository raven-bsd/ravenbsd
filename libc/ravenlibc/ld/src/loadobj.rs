// SPDX-License-Identifier: BSD-2-Clause
//
// Copyright 1996, 1997, 1998, 1999, 2000 John D. Polstra.
// Copyright 2003 Alexander Kabaev <kan@FreeBSD.ORG>.
// Copyright 2009-2013 Konstantin Belousov <kib@FreeBSD.ORG>.
// Copyright 2012 John Marino <draco@marino.st>.
// Copyright 2014-2017 The FreeBSD Foundation
// All rights reserved.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: transpiled from freebsd:libexec/rtld-elf/rtld.c @
// 133344405f532bd54ff3629a77d4c4e062f01fdb
// (file revision tag: 133344405f532bd54ff3629a77d4c4e062f01fdb)
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions
// are met:
// 1. Redistributions of source code must retain the above copyright
//    notice, this list of conditions and the following disclaimer.
// 2. Redistributions in binary form must reproduce the above copyright
//    notice, this list of conditions and the following disclaimer in the
//    documentation and/or other materials provided with the distribution.
//
// THIS SOFTWARE IS PROVIDED BY THE AUTHOR AND CONTRIBUTORS ``AS IS'' AND
// ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
// ARE DISCLAIMED.  IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS BE LIABLE
// FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
// DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
// OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
// HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
// LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
// OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
// SUCH DAMAGE.
//
//! The loaded-object table, object loading and the `DT_NEEDED` closure.

use alloc::format;
use alloc::vec::Vec;

use raven_libc_elf::debug::DebugWords;
use raven_libc_elf::{
    Arch, DigestError, Ehdr, ElfError, MemView, ObjId, ObjTable, ObjView, Phdr, RefObj, Scope,
    SearchCtx, SearchError, SliceMem, StepKind, expand_search, plan_segments,
};

use crate::arch;
use crate::errbuf::ErrBuf;
use crate::ldalloc::LdAlloc;
use crate::lock::RtldLock;
use crate::mapper::{LoaderFile, MapErrKind, Mapped, Platform, map_object};
use crate::rdebug::{LinkMapTable, RDebug};
use crate::search;
use crate::tls::TlsState;
use raven_libc_tls::layout::{LayoutError, TlsModuleIn};

/// The maximum number of objects.
pub const MAX_OBJECTS: usize = 64;
/// The maximum number of names per object.
pub const MAX_NAMES: usize = 8;
/// The maximum length of one name.
pub const MAX_NAME: usize = 128;
/// The maximum number of direct dependencies.
pub const MAX_DEPS: usize = 32;
/// The maximum number of `dlopen` DAG roots one object belongs to.
pub const MAX_DAGS: usize = 8;
/// The maximum number of library search directories.
pub const MAX_DIRS: usize = 8;

/// One ELF program header record.
const PHDR_SIZE: usize = 56;
/// The maximum number of program headers the mapping plan processes.
const MAX_PHDRS: usize = 16;

/// The ELF header and program header table read from one file.
struct ElfHeaders {
    /// The validated ELF header.
    header: Ehdr,
    /// The parsed program headers (`count` entries).
    phdrs: [Phdr; MAX_PHDRS],
    /// The number of valid program headers.
    count: usize,
    /// The number of file reads used for the header and table.
    reads: usize,
}

impl ElfHeaders {
    /// The live view must digest the same table used to construct the plan.
    fn table_vaddr(&self) -> Result<u64, LoadError> {
        use raven_libc_elf::consts::{PF_R, PT_LOAD, PT_PHDR};
        let headers = &self.phdrs[..self.count];
        let len = (self.count * PHDR_SIZE) as u64;
        let declared = headers.iter().find(|p| p.p_type == PT_PHDR);
        headers
            .iter()
            .filter(|p| p.p_type == PT_LOAD && p.p_flags & PF_R != 0)
            .find_map(|p| {
                let delta = self.header.e_phoff.checked_sub(p.p_offset)?;
                if delta.checked_add(len)? > p.p_filesz {
                    return None;
                }
                let address = p.p_vaddr.checked_add(delta)?;
                declared
                    .is_none_or(|ph| ph.p_vaddr == address)
                    .then_some(address)
            })
            .ok_or(LoadError::Elf(ElfError::BadSegment))
    }
}

/// A fixed byte string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Name {
    // One extra byte keeps a NUL after the longest accepted name; `l_name` and
    // `dlpi_name` are C strings read by applications and debuggers.
    bytes: [u8; MAX_NAME + 1],
    len: u8,
}

impl Name {
    /// An empty name.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            bytes: [0; MAX_NAME + 1],
            len: 0,
        }
    }

    /// Copy `text` into a name.
    #[must_use]
    pub fn new(text: &[u8]) -> Option<Self> {
        let len = text.len().min(MAX_NAME);
        let mut name = Self::empty();
        if let Some(slot) = name.bytes.get_mut(..len) {
            slot.copy_from_slice(text.get(..len)?);
        }
        name.len = u8::try_from(len).ok()?;
        Some(name)
    }

    /// The bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.get(..usize::from(self.len)).unwrap_or(&[])
    }

    /// Whether the name is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The NUL-terminated bytes for `link_map.l_name` and `dl_phdr_info.dlpi_name`.
    #[must_use]
    pub fn as_c_ptr(&self) -> *const u8 {
        self.bytes.as_ptr()
    }
}

/// One loaded object.
pub struct LoadedObject {
    /// The C52 view (addresses are absolute).
    pub view: ObjView,
    /// The mapping result.
    pub mapped: Mapped,
    /// The names the object is known by.
    pub names: [Name; MAX_NAMES],
    /// Number of valid names.
    pub name_count: usize,
    /// Direct dependencies.
    pub deps: [ObjId; MAX_DEPS],
    /// Number of valid dependencies.
    pub dep_count: usize,
    /// The `dlopen` DAG roots this object belongs to.
    pub dldags: [ObjId; MAX_DAGS],
    /// Number of valid `dlopen` DAG roots.
    pub dldag_count: usize,
    /// `dlopen` references.
    pub refcount: u32,
    /// `DF_1_NODELETE`.
    pub nodelete: bool,
    /// The static TLS offset.
    pub tls_offset: usize,
    /// The static TLS size.
    pub tls_size: usize,
    /// Whether the current thread's static TLS block was initialised for this object.
    pub tls_initialized: bool,
    /// `DT_RPATH` string offset, if present.
    pub rpath: Option<u32>,
    /// `DT_RUNPATH` string offset, if present.
    pub runpath: Option<u32>,
    /// Whether the object's non-IFUNC relocation phases have run.
    pub relocated: bool,
    /// Whether the IFUNC/IRELATIVE pass has run.
    pub ifunc_done: bool,
    /// Whether the finalisers have run (a static-TLS object stays mapped after `dlclose`).
    pub fini_done: bool,
    /// Whether the initialisers have run (`DT_INIT`/`DT_INIT_ARRAY`).
    pub init_done: bool,
    /// Temporary references held while an application callback runs outside the loader lock.
    pub holdcount: u32,
    /// Whether the object was loaded through `dlopen` (a closed handle rejects `dlsym`).
    pub dl_open: bool,
    /// Whether this is the process main program (never unloaded by `dlclose`).
    pub main: bool,
}

impl LoadedObject {
    /// Whether this object has a static TLS block.
    #[must_use]
    pub fn has_tls(&self) -> bool {
        self.view.tls.is_some()
    }

    /// Add one name.
    pub fn add_name(&mut self, name: &[u8]) -> bool {
        if self.name_count >= MAX_NAMES {
            return false;
        }
        let Some(value) = Name::new(name) else {
            return false;
        };
        if let Some(slot) = self.names.get_mut(self.name_count) {
            *slot = value;
            self.name_count = self.name_count.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Whether `name` is one of the aliases.
    #[must_use]
    pub fn is_named(&self, name: &[u8]) -> bool {
        self.names
            .iter()
            .take(self.name_count)
            .any(|known| known.as_bytes() == name)
    }
}

/// No thread owns the object's initialiser.
const INIT_IDLE: u8 = 0;
/// One thread is running the object's initialisers.
const INIT_RUNNING: u8 = 1;
/// The object's initialisers completed.
const INIT_DONE: u8 = 2;

/// The initialiser lifecycle decision for one `dlopen`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitAction {
    /// No object occupies the slot.
    NotLoaded,
    /// The calling thread must run the initialisers now.
    Run,
    /// Another thread is running them; the caller must wait and check again.
    Wait,
    /// The calling thread is already running them (a recursive `dlopen`).
    Reentered,
    /// The initialisers already completed.
    Done,
}

/// The object table view used by C52's scope/lookup code.
pub struct ObjectTable<'a> {
    pub(crate) objects: &'a [Option<LoadedObject>; MAX_OBJECTS],
}

impl ObjTable for ObjectTable<'_> {
    fn view(&self, id: ObjId) -> Option<&ObjView> {
        self.objects
            .get(usize::try_from(id.0).ok()?)
            .and_then(|slot| slot.as_ref())
            .map(|object| &object.view)
    }

    fn deps(&self, id: ObjId) -> &[ObjId] {
        self.objects
            .get(usize::try_from(id.0).ok().unwrap_or(usize::MAX))
            .and_then(|slot| slot.as_ref())
            .map(|object| object.deps.get(..object.dep_count).unwrap_or(&[]))
            .unwrap_or(&[])
    }

    fn dldags(&self, id: ObjId) -> &[ObjId] {
        self.objects
            .get(usize::try_from(id.0).ok().unwrap_or(usize::MAX))
            .and_then(|slot| slot.as_ref())
            .map(|object| object.dldags.get(..object.dldag_count).unwrap_or(&[]))
            .unwrap_or(&[])
    }

    fn deepbind(&self, _id: ObjId) -> bool {
        false
    }
}

/// The loader state.
pub struct Loader<P: Platform, M: MemView, A: raven_libc_elf::RelocApplier> {
    /// The platform operations.
    pub platform: P,
    /// The live memory view.
    pub mem: M,
    /// The relocation applier.
    pub applier: A,
    /// The loaded objects.
    pub objects: [Option<LoadedObject>; MAX_OBJECTS],
    /// The number of open `dlopen` handles per object (FreeBSD `Obj_Entry::dl_refcount`).
    pub dl_refs: [u32; MAX_OBJECTS],
    /// The global lookup scope.
    pub scope: Scope,
    /// Number of valid object slots.
    pub count: usize,
    /// The architecture.
    pub arch: Arch,
    /// The `r_debug` record.
    pub rdebug: RDebug,
    /// The link map.
    pub linkmap: LinkMapTable,
    /// The loader lock set.
    pub lock: RtldLock,
    /// The loader allocator.
    pub alloc: LdAlloc,
    /// The static TLS assignment state.
    pub tls: TlsState,
    /// The `dlerror` buffer.
    pub error: ErrBuf,
    /// The search path from `LD_LIBRARY_PATH`.
    pub library_path: [Name; MAX_DIRS],
    /// Number of search path entries.
    pub library_path_count: usize,
    /// `LD_PRELOAD` names.
    pub preload: [Name; 4],
    /// Number of preload entries.
    pub preload_count: usize,
    /// The trusted (not secure-exec) flag.
    pub trust: bool,
    /// `LD_DEBUG` words.
    pub debug: DebugWords,
    /// Bind every relocation now.
    pub bind_now: bool,
    /// The installed `RtldTable` address, if any.
    pub table_address: u64,
    /// Per-object initialiser state: idle, running, or done.
    ///
    /// FreeBSD `objlist_call_init` sets `init_done` before the application call and records a
    /// race it cannot close with the bind lock alone. The extra running/owner state lets a
    /// concurrent `dlopen` wait for the initialiser instead of receiving a half-initialised
    /// handle, while the owner key keeps a recursive `dlopen` from waiting on itself.
    pub init_state: [u8; MAX_OBJECTS],
    /// The thread key that owns a running initialiser (`0` when idle).
    pub init_owner: [usize; MAX_OBJECTS],
    /// `dlpi_adds`: objects added.
    pub adds: u32,
    /// `dlpi_subs`: objects removed.
    pub subs: u32,
}

impl From<MapErrKind> for LoadError {
    fn from(error: MapErrKind) -> Self {
        Self::Map(error)
    }
}

impl<P: Platform, M: MemView, A: raven_libc_elf::RelocApplier> Loader<P, M, A> {
    /// A loader with no objects.
    pub fn new(platform: P, mem: M, applier: A) -> Self {
        Self {
            platform,
            mem,
            applier,
            objects: [const { None }; MAX_OBJECTS],
            dl_refs: [0; MAX_OBJECTS],
            scope: Scope::new(ObjId(0)),
            count: 0,
            arch: arch::target_arch(),
            rdebug: RDebug::new(0),
            linkmap: LinkMapTable::new(),
            lock: RtldLock::new(),
            alloc: LdAlloc::new(),
            tls: TlsState::empty(),
            error: ErrBuf::new(),
            library_path: [Name::empty(); MAX_DIRS],
            library_path_count: 0,
            preload: [Name::empty(); 4],
            preload_count: 0,
            // Secure until the start stack says otherwise; `_rtld_main` sets this from
            // `AT_SECURE`/the published ids before any dependency or search path is used.
            trust: false,
            debug: DebugWords::default(),
            bind_now: true,
            table_address: 0,
            init_state: [INIT_IDLE; MAX_OBJECTS],
            init_owner: [0; MAX_OBJECTS],
            adds: 0,
            subs: 0,
        }
    }

    /// The object table.
    #[must_use]
    pub fn table(&self) -> ObjectTable<'_> {
        ObjectTable {
            objects: &self.objects,
        }
    }

    /// The object at `id`.
    #[must_use]
    pub fn object(&self, id: ObjId) -> Option<&LoadedObject> {
        self.objects
            .get(usize::try_from(id.0).ok()?)
            .and_then(|slot| slot.as_ref())
    }

    /// The object at `id`, mutably.
    pub fn object_mut(&mut self, id: ObjId) -> Option<&mut LoadedObject> {
        self.objects
            .get_mut(usize::try_from(id.0).ok()?)
            .and_then(|slot| slot.as_mut())
    }

    /// Reserve the initialiser run for `thread`, or report why it must not run.
    ///
    /// The transition happens under the loader lock. A running initialiser owned by `thread`
    /// is a recursive `dlopen` and must return the handle immediately; one owned by another
    /// thread must wait until [`Self::finish_init`] publishes completion.
    pub fn init_action(&mut self, id: ObjId, thread: usize) -> InitAction {
        let Ok(index) = usize::try_from(id.0) else {
            return InitAction::NotLoaded;
        };
        if self
            .objects
            .get(index)
            .and_then(|slot| slot.as_ref())
            .is_none()
        {
            return InitAction::NotLoaded;
        }
        // `init_done` is authoritative when the state was not created by this path (a host
        // helper or a future caller set it directly).
        if self.init_state.get(index).copied().unwrap_or(INIT_IDLE) == INIT_IDLE
            && self
                .objects
                .get(index)
                .and_then(|slot| slot.as_ref())
                .is_some_and(|object| object.init_done)
        {
            return InitAction::Done;
        }
        match self.init_state.get(index).copied().unwrap_or(INIT_DONE) {
            INIT_RUNNING => {
                if self.init_owner.get(index).copied().unwrap_or(0) == thread {
                    InitAction::Reentered
                } else {
                    InitAction::Wait
                }
            }
            INIT_DONE => InitAction::Done,
            _ => {
                if let Some(state) = self.init_state.get_mut(index) {
                    *state = INIT_RUNNING;
                }
                if let Some(owner) = self.init_owner.get_mut(index) {
                    *owner = thread;
                }
                InitAction::Run
            }
        }
    }

    /// Publish the initialiser completion for `id`.
    pub fn finish_init(&mut self, id: ObjId) {
        let Ok(index) = usize::try_from(id.0) else {
            return;
        };
        if let Some(state) = self.init_state.get_mut(index) {
            *state = INIT_DONE;
        }
        if let Some(owner) = self.init_owner.get_mut(index) {
            *owner = 0;
        }
    }

    /// Forget any initialiser state for a reused slot.
    fn reset_init(&mut self, index: usize) {
        if let Some(state) = self.init_state.get_mut(index) {
            *state = INIT_IDLE;
        }
        if let Some(owner) = self.init_owner.get_mut(index) {
            *owner = 0;
        }
    }

    /// Insert one object and return its id.
    pub fn insert(&mut self, object: LoadedObject) -> Option<ObjId> {
        for index in 0..MAX_OBJECTS {
            if self.objects.get(index).is_some_and(Option::is_none) {
                if let Some(slot) = self.objects.get_mut(index) {
                    *slot = Some(object);
                }
                self.reset_init(index);
                if let Some(references) = self.dl_refs.get_mut(index) {
                    *references = 0;
                }
                self.count = self.count.saturating_add(1);
                self.adds = self.adds.saturating_add(1);
                return Some(ObjId(u32::try_from(index).ok()?));
            }
        }
        None
    }

    /// The occupied-slot bit mask, indexed by object id.
    #[must_use]
    pub fn live_mask(&self) -> u64 {
        let mut mask = 0u64;
        for index in 0..MAX_OBJECTS {
            if self.objects.get(index).is_some_and(Option::is_some)
                && let Ok(bit) = u32::try_from(index)
            {
                mask |= 1u64 << bit;
            }
        }
        mask
    }

    /// Remove every object added after `before` and release it (FreeBSD `dlopen_cleanup`).
    ///
    /// Returns the number of removed objects. The caller rolls back the TLS layout first.
    pub fn rollback_loaded(&mut self, before: u64) -> usize {
        let mut removed = 0usize;
        for index in 0..MAX_OBJECTS {
            let Ok(bit) = u32::try_from(index) else {
                continue;
            };
            if before & (1u64 << bit) != 0 {
                continue;
            }
            let Some(object) = self.objects.get(index).and_then(|slot| slot.as_ref()) else {
                continue;
            };
            let base = object.mapped.base;
            let span = object.mapped.span;
            let id = ObjId(bit);
            if let Some(slot) = self.objects.get_mut(index) {
                *slot = None;
            }
            self.reset_init(index);
            if let Some(references) = self.dl_refs.get_mut(index) {
                *references = 0;
            }
            self.count = self.count.saturating_sub(1);
            self.adds = self.adds.saturating_sub(1);
            self.forget_object(id);
            let _ = self.platform.release(base, span);
            removed = removed.saturating_add(1);
        }
        removed
    }

    /// Remove one object regardless of its reference count and release its mapping.
    pub fn discard_object(&mut self, id: ObjId) {
        let Ok(index) = usize::try_from(id.0) else {
            return;
        };
        let Some(object) = self.objects.get(index).and_then(|slot| slot.as_ref()) else {
            return;
        };
        let base = object.mapped.base;
        let span = object.mapped.span;
        if let Some(slot) = self.objects.get_mut(index) {
            *slot = None;
        }
        self.reset_init(index);
        if let Some(references) = self.dl_refs.get_mut(index) {
            *references = 0;
        }
        self.count = self.count.saturating_sub(1);
        self.adds = self.adds.saturating_sub(1);
        self.forget_object(id);
        let _ = self.platform.release(base, span);
    }

    /// Drop every reference to `id` from the scope, link map and surviving object tables.
    pub fn forget_object(&mut self, id: ObjId) {
        self.scope.global.retain(|entry| *entry != id);
        self.scope.preload.retain(|entry| *entry != id);
        if self.scope.rtld == Some(id) {
            self.scope.rtld = None;
        }
        self.linkmap.delete_id(id);
        for slot in &mut self.objects {
            let Some(object) = slot.as_mut() else {
                continue;
            };
            let mut kept = 0usize;
            for read in 0..object.dep_count {
                let dependency = object.deps[read];
                if dependency != id {
                    object.deps[kept] = dependency;
                    kept = kept.saturating_add(1);
                }
            }
            object.dep_count = kept;
            let mut kept = 0usize;
            for read in 0..object.dldag_count {
                let root = object.dldags[read];
                if root != id {
                    object.dldags[kept] = root;
                    kept = kept.saturating_add(1);
                }
            }
            object.dldag_count = kept;
        }
    }

    /// Hold one reference across an application callback (FreeBSD `hold_object`).
    pub fn hold_object(&mut self, id: ObjId) {
        if let Some(object) = self.object_mut(id) {
            object.holdcount = object.holdcount.saturating_add(1);
        }
    }

    /// Release a callback reference; unload when the last reference and hold are gone.
    pub fn unhold_object(&mut self, id: ObjId) {
        let unload = match self.object_mut(id) {
            Some(object) => {
                object.holdcount = object.holdcount.saturating_sub(1);
                object.holdcount == 0
                    && object.refcount == 0
                    && object.dl_open
                    && !object.nodelete
                    && !object.has_tls()
            }
            None => false,
        };
        if unload {
            let _ = self.unload_dag(id);
        }
    }

    /// Add a search directory; a secure-exec process ignores environment paths.
    pub fn add_library_path(&mut self, path: &[u8]) -> bool {
        if !self.trust || self.library_path_count >= MAX_DIRS {
            return false;
        }
        let Some(name) = Name::new(path) else {
            return false;
        };
        if let Some(slot) = self.library_path.get_mut(self.library_path_count) {
            *slot = name;
            self.library_path_count = self.library_path_count.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Add an `LD_PRELOAD` name; secure-exec ignores it.
    pub fn add_preload(&mut self, name: &[u8]) -> bool {
        if !self.trust || self.preload_count >= self.preload.len() {
            return false;
        }
        let Some(value) = Name::new(name) else {
            return false;
        };
        if let Some(slot) = self.preload.get_mut(self.preload_count) {
            *slot = value;
            self.preload_count = self.preload_count.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Find an object by name.
    #[must_use]
    pub fn by_name(&self, name: &[u8]) -> Option<ObjId> {
        for index in 0..MAX_OBJECTS {
            if let Some(object) = self.objects.get(index).and_then(|slot| slot.as_ref())
                && object.is_named(name)
            {
                return Some(ObjId(u32::try_from(index).ok()?));
            }
        }
        None
    }

    /// Open and map one object.
    pub fn load_object(&mut self, path: &[u8], requested: &[u8]) -> Result<ObjId, LoadError> {
        if !self.trust && !search::is_absolute(path) {
            return Err(LoadError::SecurePath);
        }
        if let Some(id) = self.by_name(requested) {
            return Ok(id);
        }
        let file = self
            .platform
            .open(path)
            .map_err(|error| LoadError::Io(error.errno()))?;
        // FreeBSD `rtld-elf/rtld.c::load_object` closes the descriptor on every return path,
        // after `do_load_object` has either produced a complete object or freed the partial one.
        let result = self.load_mapped_object(&file, path, requested);
        self.platform.close(file);
        result
    }

    /// Load one `DT_NEEDED` or preload name through the donor search-and-open loop.
    ///
    /// The search and the open are one operation: [`Self::search_open`] stops at the first
    /// candidate that opens, and the mapping below uses that opened handle instead of probing
    /// and reopening the path (FreeBSD `rtld-elf/rtld.c::load_object`).
    fn load_library(
        &mut self,
        name: &[u8],
        referencing: Option<ObjId>,
    ) -> Result<ObjId, LoadError> {
        let canonical = search::canonical(name);
        if let Some(id) = self.by_name(name).or_else(|| self.by_name(canonical)) {
            return Ok(id);
        }
        let Some((path, file)) = self.search_open(canonical, referencing)? else {
            let text = core::str::from_utf8(name).unwrap_or("<name>");
            self.error
                .set(format_args!("Shared object \"{text}\" not found"));
            return Err(LoadError::NotFound);
        };
        let result = self.load_mapped_object(&file, path.as_bytes(), name);
        self.platform.close(file);
        if let Err(error) = &result {
            let text = core::str::from_utf8(path.as_bytes()).unwrap_or("<path>");
            self.error.set(format_args!(
                "{text}: {} (errno {})",
                error.text(),
                error.errno()
            ));
        }
        result
    }

    /// Read, validate, map and publish one object from an already open file.
    ///
    /// The caller owns the descriptor. A post-map rejection releases the completed mapping, so
    /// no table entry and no mapped range survive a failed load (FreeBSD `do_load_object`).
    fn load_mapped_object(
        &mut self,
        file: &LoaderFile,
        path: &[u8],
        requested: &[u8],
    ) -> Result<ObjId, LoadError> {
        P::with_text_hold(file, || self.load_held_object(file, path, requested))
    }

    fn load_held_object(
        &mut self,
        file: &LoaderFile,
        path: &[u8],
        requested: &[u8],
    ) -> Result<ObjId, LoadError> {
        let headers = self.read_elf_headers(file)?;
        let header = headers.header;
        // The loader maps ET_DYN objects; an ET_EXEC is the `ldd` static case.
        if header.e_type != 3 {
            return Err(LoadError::NotDynamic);
        }
        let phnum = headers.count;
        let plan = plan_segments(&headers.phdrs[..phnum], raven_libc_elf::object::PAGE_SIZE)
            .map_err(LoadError::Elf)?;
        let phdr_vaddr = headers.table_vaddr()?;
        let mapped = map_object(&plan, file, &mut self.platform).map_err(LoadError::Map)?;

        let view = match ObjView::digest(&self.mem, phdr_vaddr, header.e_phnum, mapped.bias) {
            Ok(view) => view,
            Err(error) => {
                self.release_mapping(&mapped);
                return Err(LoadError::Digest(error));
            }
        };
        if view.gnu_stack_exec {
            self.release_mapping(&mapped);
            return Err(LoadError::ExecutableStack);
        }
        let rpath = view.rpath;
        let runpath = view.runpath;
        let mut object = LoadedObject {
            view,
            mapped,
            names: [Name::empty(); MAX_NAMES],
            name_count: 0,
            deps: [ObjId(u32::MAX); MAX_DEPS],
            dep_count: 0,
            dldags: [ObjId(u32::MAX); MAX_DAGS],
            dldag_count: 0,
            refcount: 0,
            nodelete: false,
            tls_offset: 0,
            tls_size: 0,
            tls_initialized: false,
            rpath,
            runpath,
            relocated: false,
            ifunc_done: false,
            fini_done: false,
            init_done: false,
            holdcount: 0,
            dl_open: false,
            main: false,
        };
        object.add_name(requested);
        object.add_name(path);
        if let Some(soname) = object.view.soname
            && let Ok(name) = object.view.name_at(&self.mem, soname)
        {
            object.add_name(name);
        }
        let (base, span) = (object.mapped.base, object.mapped.span);
        match self.insert(object) {
            Some(id) => {
                self.report_map_line(&plan, headers.reads, path, "file", base);
                Ok(id)
            }
            None => {
                let _ = self.platform.release(base, span);
                Err(LoadError::TooManyObjects)
            }
        }
    }

    /// Read the ELF header and the whole program header table with one or two file reads.
    ///
    /// FreeBSD `map_object.c::get_elf_header` reads the first page and takes the program headers
    /// from it when they fit (`phdr_in_zero_page`); only an out-of-page table needs a second
    /// read. Raven keeps the same shape over the file scheme's `PREAD` instead of `mmap`.
    fn read_elf_headers(&mut self, file: &LoaderFile) -> Result<ElfHeaders, LoadError> {
        let page_len = usize::try_from(raven_libc_elf::object::PAGE_SIZE)
            .map_err(|_| LoadError::Elf(ElfError::BadEntry))?;
        let mut page = [0u8; 4096];
        let page = page
            .get_mut(..page_len)
            .ok_or(LoadError::Elf(ElfError::BadEntry))?;
        let count = self
            .platform
            .read(file, 0, page)
            .map_err(|error| LoadError::Io(error.errno()))?;
        if count < 64 || count > page.len() {
            return Err(LoadError::Elf(ElfError::Truncated));
        }
        let header = Ehdr::parse(page.get(..64).ok_or(LoadError::Elf(ElfError::Truncated))?)
            .map_err(LoadError::Elf)?;
        let phnum = usize::from(header.e_phnum);
        if phnum == 0 || phnum > MAX_PHDRS {
            return Err(LoadError::Elf(ElfError::BadEntry));
        }
        let table_len = phnum
            .checked_mul(PHDR_SIZE)
            .ok_or(LoadError::Elf(ElfError::BadEntry))?;
        let in_page = if header.e_phoff <= u64::try_from(count).unwrap_or(u64::MAX) {
            let start =
                usize::try_from(header.e_phoff).map_err(|_| LoadError::Elf(ElfError::BadEntry))?;
            start
                .checked_add(table_len)
                .filter(|end| *end <= count)
                .map(|end| (start, end))
        } else {
            None
        };
        let mut table = [0u8; MAX_PHDRS * PHDR_SIZE];
        let mut reads = 1usize;
        let bytes = match in_page {
            Some((start, end)) => page
                .get(start..end)
                .ok_or(LoadError::Elf(ElfError::BadEntry))?,
            None => {
                let table = table
                    .get_mut(..table_len)
                    .ok_or(LoadError::Elf(ElfError::BadEntry))?;
                let count = self
                    .platform
                    .read(file, header.e_phoff, table)
                    .map_err(|error| LoadError::Io(error.errno()))?;
                if count != table.len() {
                    return Err(LoadError::Elf(ElfError::Truncated));
                }
                reads = reads.saturating_add(1);
                table
            }
        };
        let mut phdrs = [Phdr::parse(&[0u8; PHDR_SIZE]).map_err(LoadError::Elf)?; MAX_PHDRS];
        for (index, slot) in phdrs.iter_mut().enumerate().take(phnum) {
            let start = index
                .checked_mul(PHDR_SIZE)
                .ok_or(LoadError::Elf(ElfError::BadEntry))?;
            let end = start
                .checked_add(PHDR_SIZE)
                .ok_or(LoadError::Elf(ElfError::BadEntry))?;
            *slot = Phdr::parse(
                bytes
                    .get(start..end)
                    .ok_or(LoadError::Elf(ElfError::BadEntry))?,
            )
            .map_err(LoadError::Elf)?;
        }
        Ok(ElfHeaders {
            header,
            phdrs,
            count: phnum,
            reads,
        })
    }

    /// Emit the per-object mapping counters for `LD_DEBUG=files`.
    ///
    /// Full file pages include text. Count the initialized bytes of private
    /// boundary pages separately from the zero suffix and whole BSS pages.
    pub(crate) fn report_map_line(
        &mut self,
        plan: &raven_libc_elf::SegmentPlan,
        reads: usize,
        name: &[u8],
        source: &str,
        base: u64,
    ) {
        if !self.debug.contains(DebugWords::FILES) {
            return;
        }
        let mut file_bytes = 0u64;
        let mut copy_bytes = 0u64;
        let mut boundary_pages = 0u64;
        let mut bss_bytes = 0u64;
        for step in &plan.steps {
            match step.kind {
                StepKind::File => file_bytes = file_bytes.saturating_add(step.len),
                StepKind::Zero => bss_bytes = bss_bytes.saturating_add(step.len),
                StepKind::Tail => {
                    let page = raven_libc_elf::object::PAGE_SIZE;
                    file_bytes = file_bytes.saturating_sub(page);
                    boundary_pages += 1;
                    copy_bytes = copy_bytes.saturating_add(page.saturating_sub(step.len));
                }
            }
        }
        // Zeroing the initfs suffix faults a complete private COW page.
        // This is the physical cost of the same logical boundary prefix.
        let bootstrap_cow_bytes = if source == "initfs" {
            boundary_pages * raven_libc_elf::object::PAGE_SIZE
        } else {
            0
        };
        let name = core::str::from_utf8(name).unwrap_or("<object>");
        let line = format!(
            "ld-map: object={name} header_reads={reads} file_bytes={file_bytes} copy_bytes={copy_bytes} steps={} source={source} base={base:#x} boundary_pages={boundary_pages} bss_bytes={bss_bytes} bootstrap_cow_bytes={bootstrap_cow_bytes}\n",
            plan.steps.len()
        );
        self.platform.debug_write(line.as_bytes());
    }

    /// Release one completed mapping.
    fn release_mapping(&mut self, mapped: &Mapped) {
        let _ = self.platform.release(mapped.base, mapped.span);
    }

    /// Load the `DT_NEEDED` closure of `root`, breadth-first.
    pub fn load_needed_objects(&mut self, root: ObjId) -> Result<(), LoadError> {
        let mut index = 0usize;
        let mut queue = [ObjId(u32::MAX); MAX_OBJECTS];
        queue[0] = root;
        let mut queue_len = 1usize;
        while index < queue_len {
            let id = queue[index];
            index = index.saturating_add(1);
            let needed = {
                let Some(object) = self.object(id) else {
                    continue;
                };
                let mut names = [Name::empty(); MAX_DEPS];
                let mut count = 0usize;
                for offset in &object.view.needed {
                    if let Ok(name) = object.view.name_at(&self.mem, *offset)
                        && count < MAX_DEPS
                        && let Some(name) = Name::new(name)
                    {
                        names[count] = name;
                        count = count.saturating_add(1);
                    }
                }
                (names, count)
            };
            let (names, count) = needed;
            for name in names.iter().take(count) {
                let loaded = self.load_library(name.as_bytes(), Some(id))?;
                if let Some(object) = self.object_mut(id)
                    && object.dep_count < MAX_DEPS
                {
                    object.deps[object.dep_count] = loaded;
                    object.dep_count = object.dep_count.saturating_add(1);
                }
                if queue_len < MAX_OBJECTS {
                    queue[queue_len] = loaded;
                    queue_len = queue_len.saturating_add(1);
                }
            }
        }
        // A loaded root owns its dependency closure until the matching `dlclose`/process exit.
        // FreeBSD takes the same reference in `_rtld`'s startup loop and in `dlopen_object`
        // (`ref_dag`); taking it here keeps the closure load and its lifetime one operation.
        self.ref_dag(root);
        Ok(())
    }

    /// Record `root` as a `dlopen` DAG root for `root` and every object in its dependency closure.
    ///
    /// FreeBSD `rtld-elf/rtld.c` keeps `obj->dldags` so `symlook_default` searches every group
    /// an object belongs to. A `RTLD_LOCAL` root is not in the global scope, so its own closure
    /// is the only place a second-level dependency's symbols can be found.
    pub fn add_dl_open_dag(&mut self, root: ObjId) {
        let mut queue = [ObjId(u32::MAX); MAX_OBJECTS];
        let mut visited = [ObjId(u32::MAX); MAX_OBJECTS];
        queue[0] = root;
        let mut queue_len = 1usize;
        let mut visited_len = 0usize;
        let mut index = 0usize;
        while index < queue_len {
            let id = queue[index];
            index = index.saturating_add(1);
            if visited[..visited_len].contains(&id) {
                continue;
            }
            if visited_len < MAX_OBJECTS {
                visited[visited_len] = id;
                visited_len = visited_len.saturating_add(1);
            }
            let mut deps = [ObjId(u32::MAX); MAX_DEPS];
            let mut dep_count = 0usize;
            if let Some(object) = self.object(id) {
                dep_count = object.dep_count.min(MAX_DEPS);
                deps[..dep_count].copy_from_slice(&object.deps[..dep_count]);
            }
            if let Some(object) = self.object_mut(id)
                && object.dldag_count < MAX_DAGS
                && !object.dldags[..object.dldag_count].contains(&root)
            {
                object.dldags[object.dldag_count] = root;
                object.dldag_count = object.dldag_count.saturating_add(1);
            }
            for dep in deps.iter().take(dep_count) {
                if queue_len < MAX_OBJECTS {
                    queue[queue_len] = *dep;
                    queue_len = queue_len.saturating_add(1);
                }
            }
        }
    }

    /// Load the stored `LD_PRELOAD` names in order and put them at the head of the global scope.
    pub fn load_preload_objects(&mut self) -> Result<(), LoadError> {
        let count = self.preload_count;
        for index in 0..count {
            let Some(name) = self.preload.get(index).copied() else {
                continue;
            };
            let id = self.load_library(name.as_bytes(), None)?;
            self.load_needed_objects(id)?;
            if !self.scope.preload.contains(&id) {
                self.scope.preload.push(id);
            }
            self.debug_write(DebugWords::FILES, b"preload\n");
        }
        Ok(())
    }

    /// Write one `LD_DEBUG` line when the word is selected.
    pub fn debug_write(&mut self, word: u32, bytes: &[u8]) {
        if self.debug.contains(word) {
            self.platform.debug_write(bytes);
        }
    }

    /// Assign a static TLS offset to every loaded object that has a `PT_TLS`, in load order.
    pub fn assign_tls_offsets(&mut self) -> Result<(), LoadError> {
        for index in 0..MAX_OBJECTS {
            let Some(object) = self.objects.get(index).and_then(|slot| slot.as_ref()) else {
                continue;
            };
            if object.tls_size != 0 {
                continue;
            }
            let Some(tls) = object.view.tls else {
                continue;
            };
            let module = TlsModuleIn::new(
                usize::try_from(tls.vaddr).map_err(|_| LoadError::Tls(LayoutError::Overflow))?,
                usize::try_from(tls.filesz).map_err(|_| LoadError::Tls(LayoutError::Overflow))?,
                usize::try_from(tls.memsz).map_err(|_| LoadError::Tls(LayoutError::Overflow))?,
                usize::try_from(tls.align).map_err(|_| LoadError::Tls(LayoutError::Overflow))?,
            );
            let offset = self.tls.assign(module).map_err(LoadError::Tls)?;
            let Some(id) = u32::try_from(index).ok().map(ObjId) else {
                continue;
            };
            if let Some(object) = self.object_mut(id) {
                object.tls_offset = offset;
                object.tls_size = usize::try_from(tls.memsz).unwrap_or(0);
            }
            self.applier.set_tls_offset(id, offset);
        }
        Ok(())
    }

    /// Initialise a newly loaded object's static TLS image for the current thread.
    ///
    /// `dlopen` calls this after [`Self::assign_tls_offsets`] and before the object's
    /// relocations and constructors. The offset is already recorded by the applier; this copies
    /// the module's `.tdata` bytes into the current thread's reserved static TLS block. The flag
    /// keeps a second `dlopen` of the same path from overwriting values the program changed.
    pub fn init_static_tls(&mut self, id: ObjId) -> Result<(), LoadError> {
        let Some(object) = self.object(id) else {
            return Ok(());
        };
        if object.tls_initialized || object.tls_size == 0 {
            return Ok(());
        }
        let Some(tls) = object.view.tls else {
            if let Some(object) = self.object_mut(id) {
                object.tls_initialized = true;
            }
            return Ok(());
        };
        if tls.filesz != 0 {
            self.applier
                .init_static_tls(id, tls.vaddr, tls.filesz)
                .map_err(|_| LoadError::Tls(LayoutError::Overflow))?;
        }
        if let Some(object) = self.object_mut(id) {
            object.tls_initialized = true;
        }
        Ok(())
    }

    /// Record one object in the `r_debug` link map.
    pub fn register_linkmap(&mut self, id: ObjId) {
        let Some((addr, ld, name)) = self.object(id).map(|object| {
            let index = usize::from(object.name_count > 1);
            (
                object.mapped.base,
                object.view.dynamic,
                object
                    .names
                    .get(index)
                    .map_or(core::ptr::null(), Name::as_c_ptr) as u64,
            )
        }) else {
            return;
        };
        let _ = self.linkmap.add(id, addr, ld, name);
    }

    /// Find a library by name, using the global search order.
    #[must_use]
    pub fn find_library(&mut self, name: &[u8]) -> Option<Name> {
        self.find_library_for(name, None).ok().flatten()
    }

    /// Find a library for a referencing object.
    ///
    /// Order: `DT_RPATH` (only without `DT_RUNPATH`), the main program's `DT_RPATH`,
    /// `LD_LIBRARY_PATH`, `DT_RUNPATH`, then the default directories.
    ///
    /// The chosen candidate is the first one that actually opens, so the caller can use the
    /// open handle instead of a syntactically plausible name.
    ///
    /// # Errors
    ///
    /// `SecurePath` for a relative path in secure mode.
    pub fn find_library_for(
        &mut self,
        name: &[u8],
        referencing: Option<ObjId>,
    ) -> Result<Option<Name>, LoadError> {
        let Some((path, file)) = self.search_open(name, referencing)? else {
            return Ok(None);
        };
        self.platform.close(file);
        Ok(Some(path))
    }

    /// Enumerate the ordered search candidates and return the first one that opens.
    ///
    /// This is the donor's `search_library_path`/`path_enumerate`/`try_library_path` loop:
    /// `expand_search` expands `$ORIGIN` and the path order, and a failed open continues with
    /// the next candidate. The successful open is returned with its path so the caller maps
    /// from the actual handle.
    fn search_open(
        &mut self,
        name: &[u8],
        referencing: Option<ObjId>,
    ) -> Result<Option<(Name, LoaderFile)>, LoadError> {
        let canonical = search::canonical(name);
        let (rpath, runpath, is_main) = match referencing.and_then(|id| self.object(id)) {
            Some(object) => (
                object
                    .rpath
                    .and_then(|offset| object.view.name_at(&self.mem, offset).ok())
                    .map(<[u8]>::to_vec),
                object
                    .runpath
                    .and_then(|offset| object.view.name_at(&self.mem, offset).ok())
                    .map(<[u8]>::to_vec),
                referencing == Some(self.scope.main),
            ),
            None => (None, None, false),
        };
        let main_rpath = self.object(self.scope.main).and_then(|object| {
            object
                .rpath
                .and_then(|offset| object.view.name_at(&self.mem, offset).ok())
                .map(<[u8]>::to_vec)
        });
        let mut library_path = Vec::new();
        for index in 0..self.library_path_count {
            if index != 0 {
                library_path.push(b':');
            }
            if let Some(directory) = self.library_path.get(index) {
                library_path.extend_from_slice(directory.as_bytes());
            }
        }
        let candidates = {
            let origin_of = |id| self.object_origin(id);
            let context = SearchCtx {
                trust: self.trust,
                ld_library_path: (!library_path.is_empty()).then_some(library_path.as_slice()),
                library_path_rpath: false,
                main_rpath: main_rpath.as_deref(),
                default_dirs: &search::DEFAULT_DIRS,
                origin_of: &origin_of,
                platform: self.arch.name().as_bytes(),
            };
            let reference = referencing.map(|id| RefObj {
                id,
                rpath: rpath.as_deref(),
                runpath: runpath.as_deref(),
                nodeflib: false,
                is_main,
            });
            match expand_search(&context, canonical, reference) {
                Ok(candidates) => candidates,
                Err(SearchError::NotAbsolute) => return Err(LoadError::SecurePath),
                Err(error) => return Err(LoadError::Search(error)),
            }
        };
        for candidate in candidates {
            let Ok(file) = self.platform.open(&candidate) else {
                continue;
            };
            let Some(path) = Name::new(&candidate) else {
                self.platform.close(file);
                continue;
            };
            if path.as_bytes() != candidate.as_slice() {
                self.platform.close(file);
                continue;
            }
            return Ok(Some((path, file)));
        }
        Ok(None)
    }

    /// The directory of the object's loaded path, for `$ORIGIN` substitution.
    fn object_origin(&self, id: ObjId) -> Option<Vec<u8>> {
        let object = self.object(id)?;
        let names = object.names.get(..object.name_count)?;
        let preferred = usize::from(object.name_count > 1);
        let path = names
            .get(preferred)
            .map(Name::as_bytes)
            .filter(|bytes| bytes.contains(&b'/'))
            .or_else(|| {
                names
                    .iter()
                    .map(Name::as_bytes)
                    .find(|bytes| bytes.contains(&b'/'))
            })?;
        let end = path.iter().rposition(|byte| *byte == b'/')?;
        let end = if end == 0 { 1 } else { end };
        Some(path.get(..end)?.to_vec())
    }
}

/// Why a load failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// A file or read error.
    Io(i32),
    /// A malformed ELF.
    Elf(ElfError),
    /// A digest error.
    Digest(DigestError),
    /// A mapping error.
    Map(MapErrKind),
    /// The library was not found.
    NotFound,
    /// The object table is full.
    TooManyObjects,
    /// `PT_GNU_STACK` is executable.
    ExecutableStack,
    /// A relocation error.
    Reloc(raven_libc_elf::RelocError),
    /// A static TLS layout error.
    Tls(LayoutError),
    /// Secure-exec refused direct execution.
    Tainted,
    /// A malformed direct-execution command line.
    BadDirectArgs,
    /// Secure mode refused a relative path.
    SecurePath,
    /// The library search path could not be expanded.
    Search(SearchError),
    /// The object is not a dynamic executable (the `ldd` static case).
    NotDynamic,
}

impl LoadError {
    /// The stable message suffix used by the entry glue's `dlerror`-style diagnostics.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::Io(_) => "I/O error",
            Self::Elf(ElfError::BadSegment) => "segment is writable and executable",
            Self::Elf(_) => "invalid ELF object",
            Self::Digest(DigestError::TextRel) => "text relocations not supported",
            Self::Digest(_) => "invalid dynamic section",
            Self::Map(_) => "cannot map segment",
            Self::NotFound => "shared object not found",
            Self::TooManyObjects => "too many loaded objects",
            Self::ExecutableStack => "executable stack",
            Self::Reloc(_) => "relocation failed",
            Self::Tls(_) => "No space available for static Thread Local Storage",
            Self::Tainted => "Tainted process refusing to run binary",
            Self::BadDirectArgs => "bad direct-execution arguments",
            Self::SecurePath => "relative path refused in secure mode",
            Self::Search(SearchError::NotAbsolute) => "relative path refused in secure mode",
            Self::Search(SearchError::PathTooLong) => "library path too long",
            Self::Search(SearchError::TooManyCandidates) => "too many library search candidates",
            Self::NotDynamic => "not a dynamic executable",
        }
    }

    /// The C `errno` for this failure.
    #[must_use]
    pub const fn errno(self) -> i32 {
        match self {
            Self::Io(value) => value,
            Self::Elf(_) | Self::Digest(_) => 8,
            Self::Map(error) => error.errno(),
            Self::NotFound => 2,
            Self::TooManyObjects => 12,
            Self::ExecutableStack => 8,
            Self::Reloc(_) => 8,
            Self::Tls(_) => 12,
            Self::Tainted | Self::BadDirectArgs | Self::SecurePath => 1,
            Self::Search(SearchError::NotAbsolute) => raven_libc_abi::errno::EACCES,
            Self::Search(SearchError::PathTooLong) => raven_libc_abi::errno::ENAMETOOLONG,
            Self::Search(SearchError::TooManyCandidates) => raven_libc_abi::errno::E2BIG,
            Self::NotDynamic => 1,
        }
    }
}

/// A helper for the host test: map one file from a byte slice (not used on target).
pub fn digest_slice(
    bytes: &[u8],
    phdr_vaddr: u64,
    phnum: u16,
    bias: u64,
) -> Result<ObjView, DigestError> {
    let mem = SliceMem::new(0, bytes);
    ObjView::digest(&mem, phdr_vaddr, phnum, bias)
}

#[cfg(test)]
#[path = "loadobj_ut.rs"]
mod tests;

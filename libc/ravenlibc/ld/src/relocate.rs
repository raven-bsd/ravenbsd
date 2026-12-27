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
//! Relocation phases, the symbol resolver and the RELRO/IFUNC order.

use alloc::vec::Vec;

use raven_libc_elf::{
    BindMode, IfuncArg, MemView, ObjId, ObjTable, ObjView, Phase, RelocError, SymDef, SymLook,
    SymResolver, VersionError, apply_object, consts::STB_LOCAL, consts::STT_GNU_IFUNC,
    consts::STT_TLS, fetch_ventry, lookup::VerRef, scope::symlook_default,
};

use crate::loadobj::{LoadError, Loader, ObjectTable};
use crate::mapper::{Platform, Prot};

/// The resolver handed to C52's relocation engine.
struct Resolver<'a, M: MemView> {
    table: &'a ObjectTable<'a>,
    mem: &'a M,
    scope: &'a raven_libc_elf::Scope,
    dynamic_weak: bool,
    /// Per-object symbol cache: `None` is unresolved, `Some(None)` is a cached weak undefined,
    /// `Some(Some(def))` is the cached definition (FreeBSD `SymCache` in `find_symdef`).
    cache: &'a mut [Option<Option<SymDef>>],
    /// The number of scope lookups actually performed (used by the relocation unit test).
    #[cfg(test)]
    lookups: usize,
}

impl<M: MemView> SymResolver for Resolver<'_, M> {
    fn resolve(
        &mut self,
        referencing: ObjId,
        sym_index: u32,
    ) -> Result<Option<SymDef>, RelocError> {
        let index = usize::try_from(sym_index).map_err(|_| RelocError::BadSymbol)?;
        let cached = self
            .cache
            .get(index)
            .copied()
            .ok_or(RelocError::BadSymbol)?;
        if let Some(definition) = cached {
            return Ok(definition);
        }
        let view = self.table.view(referencing).ok_or(RelocError::BadSymbol)?;
        let sym = view.sym(self.mem, sym_index).ok_or(RelocError::BadSymbol)?;
        let definition = if sym.bind() == STB_LOCAL {
            // FreeBSD `find_symdef`: a local symbol binds to the referencing module; skipping
            // the scope lookup is both the donor behaviour and the fast path for `.text`
            // relative symbols.
            let is_tls = sym.typ() == STT_TLS;
            Some(SymDef {
                obj: referencing,
                value: if is_tls {
                    sym.value
                } else {
                    view.bias.saturating_add(sym.value)
                },
                st_value: sym.value,
                size: sym.size,
                is_ifunc: sym.typ() == STT_GNU_IFUNC,
                is_tls,
                weak_undef: false,
            })
        } else {
            let name = view
                .name_at(self.mem, sym.name)
                .map_err(|_| RelocError::BadSymbol)?;
            let mut request = SymLook::new(name);
            // FreeBSD `find_symdef`: a nonlocal reference carries the version entry its own
            // `DT_VERSYM`/`DT_VERNEED` tables name, so the lookup selects that exact version
            // instead of the dependency's default definition.
            if let Some(entry) =
                fetch_ventry(view, self.mem, sym_index).map_err(|_| RelocError::BadSymbol)?
            {
                let version = view
                    .name_at(self.mem, entry.name_off)
                    .map_err(|_| RelocError::BadSymbol)?;
                let file = match entry.file_off {
                    Some(offset) => Some(
                        view.name_at(self.mem, offset)
                            .map_err(|_| RelocError::BadSymbol)?,
                    ),
                    None => None,
                };
                request = request.with_version(VerRef {
                    name: version,
                    hash: entry.hash,
                    weak: entry.weak,
                    file,
                });
            }
            #[cfg(test)]
            {
                self.lookups = self.lookups.saturating_add(1);
            }
            let hit = symlook_default(
                self.table,
                self.mem,
                self.scope,
                &request,
                referencing,
                self.dynamic_weak,
            )
            .map_err(|_| RelocError::BadSymbol)?;
            match hit {
                Some(hit) => Some(SymDef {
                    obj: hit.obj,
                    value: hit.value,
                    st_value: hit.sym.value,
                    size: hit.sym.size,
                    is_ifunc: hit.is_ifunc,
                    is_tls: hit.is_tls,
                    weak_undef: false,
                }),
                None if sym.bind() == raven_libc_elf::consts::STB_WEAK => None,
                None => return Err(RelocError::Undefined(sym_index)),
            }
        };
        if let Some(slot) = self.cache.get_mut(index) {
            *slot = Some(definition);
        }
        Ok(definition)
    }
}

impl<P: Platform, M: MemView, A: raven_libc_elf::RelocApplier> Loader<P, M, A> {
    /// Relocate every loaded object: non-PLT, RELR, PLT, then the deferred IFUNC pass.
    pub fn relocate_all(&mut self) -> Result<(), LoadError> {
        self.verify_versions()?;
        // An object that left the table without a `dlclose` (a released callback hold, a direct
        // unload) returns its descriptor slots before new relocations consume the bounded table.
        // Live objects, including retained TLS/NODELETE ones, keep theirs.
        crate::dlfcn::release_tls_desc_not_in(self.live_mask());
        let cache_len = self.symbol_cache_len();
        let mut cache = Vec::new();
        cache.resize(cache_len, None);
        for index in 0..crate::loadobj::MAX_OBJECTS {
            let Ok(index) = u32::try_from(index) else {
                continue;
            };
            let id = ObjId(index);
            let Some(object) = self.object(id) else {
                continue;
            };
            if object.relocated {
                continue;
            }
            let count = usize::try_from(object.view.dynsymcount).unwrap_or(0);
            if let Some(prefix) = cache.get_mut(..count) {
                prefix.fill(None);
            }
            self.relocate_one(id, Phase::NonPlt, &mut cache)?;
            self.relocate_one(id, Phase::Relr, &mut cache)?;
            self.relocate_one(id, Phase::Plt, &mut cache)?;
            if let Some(object) = self.object_mut(id) {
                object.relocated = true;
            }
        }
        self.ifunc_pass_with_cache(&mut cache)?;
        self.enforce_relro()
    }

    /// Admit every loaded object's `DT_VERNEED` requirements before relocating it.
    ///
    /// This is the startup and `dlopen` admission point because [`Self::relocate_all`] is the
    /// one path both take (FreeBSD `rtld_verify_versions`). The first unsatisfied requirement is
    /// named in the `dlerror` buffer and fails the load; the loader never binds a missing
    /// version to a default definition.
    fn verify_versions(&mut self) -> Result<(), LoadError> {
        let mut failure = None;
        for index in 0..crate::loadobj::MAX_OBJECTS {
            let Ok(index) = u32::try_from(index) else {
                continue;
            };
            let id = ObjId(index);
            let table = self.table();
            let Some(view) = table.view(id) else {
                continue;
            };
            let mem = &self.mem;
            let names = |name_id: ObjId| -> Vec<Vec<u8>> {
                let Ok(index) = usize::try_from(name_id.0) else {
                    return Vec::new();
                };
                self.objects
                    .get(index)
                    .and_then(|slot| slot.as_ref())
                    .map(|object| {
                        object
                            .names
                            .get(..object.name_count)
                            .unwrap_or(&[])
                            .iter()
                            .map(|name| name.as_bytes().to_vec())
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let locate =
                |name: &[u8]| raven_libc_elf::locate_dependency(view, mem, name, &table, &names);
            if let Err(error) = raven_libc_elf::verify_object_versions(view, mem, &locate, &table) {
                let object_name = self
                    .object(id)
                    .and_then(|object| object.names.get(..object.name_count))
                    .and_then(|names| names.first())
                    .map(|name| name.as_bytes().to_vec())
                    .unwrap_or_default();
                failure = Some(version_failure_text(&object_name, view, mem, error));
                break;
            }
        }
        if let Some(text) = failure {
            self.error.set(format_args!("{text}"));
            return Err(LoadError::Reloc(RelocError::BadSymbol));
        }
        Ok(())
    }

    /// The largest symbol table among the loaded objects, for one reusable relocation cache.
    fn symbol_cache_len(&self) -> usize {
        self.objects
            .iter()
            .flatten()
            .map(|object| usize::try_from(object.view.dynsymcount).unwrap_or(0))
            .max()
            .unwrap_or(0)
    }

    fn relocate_one(
        &mut self,
        id: ObjId,
        phase: Phase,
        cache: &mut [Option<Option<SymDef>>],
    ) -> Result<(), LoadError> {
        let table = ObjectTable {
            objects: &self.objects,
        };
        let view = table.view(id).ok_or(LoadError::TooManyObjects)?;
        let count = usize::try_from(view.dynsymcount).unwrap_or(0);
        let cache = cache.get_mut(..count).ok_or(LoadError::TooManyObjects)?;
        let mem = &self.mem;
        let scope = &self.scope;
        let applier = &mut self.applier;
        let mut resolver = Resolver {
            table: &table,
            mem,
            scope,
            dynamic_weak: true,
            cache,
            #[cfg(test)]
            lookups: 0,
        };
        let result = apply_object(
            self.arch,
            id,
            view,
            self.scope.main == id,
            mem,
            &mut resolver,
            applier,
            BindMode::Now,
            phase,
            &IfuncArg {
                hwcap: 0,
                hwcap2: 0,
            },
        );
        if let Err(error) = result {
            let phase_name = match phase {
                Phase::NonPlt => "non-plt",
                Phase::Relr => "relr",
                Phase::Plt => "plt",
                Phase::Ifunc => "ifunc",
            };
            self.error.set(format_args!("{phase_name}: {error:?}"));
            return Err(LoadError::Reloc(error));
        }
        Ok(())
    }

    /// The IFUNC/IRELATIVE pass, after every other relocation.
    pub fn ifunc_pass(&mut self) -> Result<(), LoadError> {
        let cache_len = self.symbol_cache_len();
        let mut cache = Vec::new();
        cache.resize(cache_len, None);
        self.ifunc_pass_with_cache(&mut cache)
    }

    fn ifunc_pass_with_cache(
        &mut self,
        cache: &mut [Option<Option<SymDef>>],
    ) -> Result<(), LoadError> {
        for index in 0..crate::loadobj::MAX_OBJECTS {
            let Ok(index) = u32::try_from(index) else {
                continue;
            };
            let id = ObjId(index);
            let Some(object) = self.object(id) else {
                continue;
            };
            if object.ifunc_done {
                continue;
            }
            let count = usize::try_from(object.view.dynsymcount).unwrap_or(0);
            if let Some(prefix) = cache.get_mut(..count) {
                prefix.fill(None);
            }
            self.relocate_one(id, Phase::Ifunc, cache)?;
            if let Some(object) = self.object_mut(id) {
                object.ifunc_done = true;
            }
        }
        Ok(())
    }

    /// Enforce `PT_GNU_RELRO` after the IFUNC pass.
    pub fn enforce_relro(&mut self) -> Result<(), LoadError> {
        for index in 0..crate::loadobj::MAX_OBJECTS {
            let Ok(index) = u32::try_from(index) else {
                continue;
            };
            let range = self
                .object(ObjId(index))
                .and_then(|object| object.view.relro);
            if let Some((start, end)) = range {
                let start = start & !0xfff;
                let len = end.saturating_sub(start);
                if len != 0 {
                    self.platform
                        .protect(start, len, Prot::READ)
                        .map_err(LoadError::Map)?;
                }
            }
        }
        Ok(())
    }
}

/// Build the donor diagnostic for one failed version requirement.
fn version_failure_text(
    object_name: &[u8],
    view: &ObjView,
    mem: &dyn MemView,
    error: VersionError,
) -> alloc::string::String {
    let object = core::str::from_utf8(object_name).unwrap_or("<object>");
    match error {
        VersionError::Unsatisfied {
            version, library, ..
        } => {
            let version = view.name_at(mem, version).unwrap_or(b"<version>");
            let library = view.name_at(mem, library).unwrap_or(b"<library>");
            let version = core::str::from_utf8(version).unwrap_or("<version>");
            let library = core::str::from_utf8(library).unwrap_or("<library>");
            // FreeBSD `check_object_provided_version`:
            // "%s: version %s required by %s not found".
            alloc::format!("{library}: version {version} required by {object} not found")
        }
        VersionError::MissingDependency => {
            alloc::format!("{object}: version dependency not loaded")
        }
        VersionError::BadTable => alloc::format!("{object}: bad version table"),
    }
}

#[cfg(test)]
#[path = "relocate_ut.rs"]
mod tests;

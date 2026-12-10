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
//! The `r_debug` protocol: the object list a debugger reads and `dlinfo` returns.

use core::ptr;

use raven_libc_elf::ObjId;

/// The maximum number of link-map entries.
pub const MAX_MAP: usize = 64;

/// One public `struct link_map` record.
///
/// The first five fields are the public C layout from `include/link.h`. The object id follows
/// them and is private to the loader; a caller that reads the declared C struct never sees it.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LinkMap {
    /// The base address (`ElfW(Addr)`).
    pub l_addr: u64,
    /// The NUL-terminated object name.
    pub l_name: u64,
    /// The dynamic section address.
    pub l_ld: u64,
    /// The next object.
    pub l_next: *mut LinkMap,
    /// The previous object.
    pub l_prev: *mut LinkMap,
    /// The loader object id.
    pub id: u32,
}

impl LinkMap {
    /// An empty record.
    pub const EMPTY: Self = Self {
        l_addr: 0,
        l_name: 0,
        l_ld: 0,
        l_next: ptr::null_mut(),
        l_prev: ptr::null_mut(),
        id: 0,
    };
}

impl Default for LinkMap {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// One object record used to rebuild the live link map.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkRecord {
    /// The loader object id.
    pub id: u32,
    /// The mapped base.
    pub addr: u64,
    /// The dynamic section address.
    pub ld: u64,
    /// The NUL-terminated object name address.
    pub name: u64,
}

/// The `r_debug` record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RDebug {
    /// `r_version`.
    pub version: i32,
    /// Head of the link map.
    pub head: u32,
    /// `r_brk`: the debugger breakpoint.
    pub brk: u64,
    /// `RT_ADD`/`RT_DELETE`/`RT_CONSISTENT`.
    pub state: i32,
    /// `r_ldbase`.
    pub ldbase: u64,
}

impl RDebug {
    /// A consistent, empty record.
    #[must_use]
    pub const fn new(ldbase: u64) -> Self {
        Self {
            version: 1,
            head: u32::MAX,
            brk: 0,
            state: 0,
            ldbase,
        }
    }
}

/// The link-map table.
pub struct LinkMapTable {
    entries: [LinkMap; MAX_MAP],
    used: [bool; MAX_MAP],
    count: usize,
}

impl LinkMapTable {
    /// An empty table.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: [LinkMap::EMPTY; MAX_MAP],
            used: [false; MAX_MAP],
            count: 0,
        }
    }

    /// Add an object; returns its link-map index.
    pub fn add(&mut self, id: ObjId, addr: u64, ld: u64, name: u64) -> Option<u32> {
        for index in 0..MAX_MAP {
            if self.used.get(index).copied() == Some(false) {
                let slot = self.entries.get_mut(index)?;
                slot.l_addr = addr;
                slot.l_name = name;
                slot.l_ld = ld;
                slot.id = id.0;
                slot.l_next = ptr::null_mut();
                slot.l_prev = ptr::null_mut();
                if let Some(used) = self.used.get_mut(index) {
                    *used = true;
                }
                self.count = self.count.saturating_add(1);
                return u32::try_from(index).ok();
            }
        }
        None
    }

    /// Remove an object.
    pub fn delete(&mut self, index: u32) -> bool {
        let Ok(index) = usize::try_from(index) else {
            return false;
        };
        match self.used.get_mut(index) {
            Some(used) if *used => {
                *used = false;
                self.count = self.count.saturating_sub(1);
                true
            }
            _ => false,
        }
    }

    /// Remove the entry for `id`, wherever it sits (FreeBSD `linkmap_delete`).
    pub fn delete_id(&mut self, id: ObjId) -> bool {
        for index in 0..MAX_MAP {
            if self.used.get(index).copied() != Some(true) {
                continue;
            }
            let matches = self
                .entries
                .get(index)
                .is_some_and(|entry| entry.id == id.0);
            if matches {
                if let Some(used) = self.used.get_mut(index) {
                    *used = false;
                }
                self.count = self.count.saturating_sub(1);
                return true;
            }
        }
        false
    }

    /// Rebuild the live records and their neighbours in object order.
    ///
    /// FreeBSD keeps one `struct link_map` inside each `Obj_Entry`; Raven rebuilds the fixed
    /// table from the live object records so `l_next`/`l_prev` follow the live list.
    pub fn sync(&mut self, records: &[LinkRecord]) {
        self.entries = [LinkMap::EMPTY; MAX_MAP];
        self.used = [false; MAX_MAP];
        self.count = 0;
        for (index, record) in records.iter().take(MAX_MAP).enumerate() {
            if let Some(slot) = self.entries.get_mut(index) {
                slot.l_addr = record.addr;
                slot.l_name = record.name;
                slot.l_ld = record.ld;
                slot.id = record.id;
            }
            if let Some(used) = self.used.get_mut(index) {
                *used = true;
            }
            self.count = self.count.saturating_add(1);
        }
        let mut next = [ptr::null_mut(); MAX_MAP];
        let mut prev = [ptr::null_mut(); MAX_MAP];
        for index in 0..self.count {
            if let Some(after) = index.checked_add(1).filter(|after| *after < self.count) {
                next[index] = core::ptr::addr_of!(self.entries[after]) as *mut LinkMap;
            }
            if let Some(before) = index.checked_sub(1) {
                prev[index] = core::ptr::addr_of!(self.entries[before]) as *mut LinkMap;
            }
        }
        for index in 0..self.count {
            if let Some(slot) = self.entries.get_mut(index) {
                slot.l_next = next[index];
                slot.l_prev = prev[index];
            }
        }
    }

    /// The record for `id`, if it is live.
    #[must_use]
    pub fn find(&self, id: ObjId) -> Option<*mut LinkMap> {
        for index in 0..MAX_MAP {
            if self.used.get(index).copied() != Some(true) {
                continue;
            }
            let matches = self
                .entries
                .get(index)
                .is_some_and(|entry| entry.id == id.0);
            if matches {
                return Some(core::ptr::addr_of!(self.entries[index]) as *mut LinkMap);
            }
        }
        None
    }

    /// The entry at `index`.
    #[must_use]
    pub fn get(&self, index: u32) -> Option<&LinkMap> {
        let index = usize::try_from(index).ok()?;
        if self.used.get(index).copied() == Some(true) {
            self.entries.get(index)
        } else {
            None
        }
    }

    /// The number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether the table is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

impl Default for LinkMapTable {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "rdebug_ut.rs"]
mod tests;

// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2010 The NetBSD Foundation, Inc.
// All rights reserved.
// This code is derived from software contributed to The NetBSD Foundation
// by Matthias Scheler.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: transpiled from netbsd:lib/libc/stdlib/_env.c @ 36eddebcc36cb0775aa2962005b9c05419a6ff01
// (file revision tag: $NetBSD: _env.c,v 1.15 2024/01/02 19:27:26 christos Exp $)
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
// THIS SOFTWARE IS PROVIDED BY THE NETBSD FOUNDATION, INC. AND CONTRIBUTORS
// ``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
// TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR
// PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE FOUNDATION OR CONTRIBUTORS
// BE LIABLE
// FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
// DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
// OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
// HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
// LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
// OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
// SUCH DAMAGE.

//! The environment table.
//!
//! Deviation D-2 (A-stdlib-9) is narrowed deliberately: no stored string is ever freed, so a
//! pointer returned by `getenv` stays readable for the process lifetime. An entry allocated by
//! `setenv` with enough value space is rewritten in place on replacement (FreeBSD
//! `lib/libc/stdlib/getenv.c::__setenv`); its address and allocation stay the same while its
//! value bytes change, which is the donor's reuse lifetime. Entries adopted from the program or
//! stored by `putenv` are never reused or freed. A new entry is staged in [`StagedEntry`] and
//! only leaked after its array is published, so a failed transaction retains nothing.
//!
//! The donor's red-black ownership tree exists only to decide `free()` and is not translated
//! (`// RavenBSD: not translated: ownership tree, no frees (D-2)`).

use alloc::boxed::Box;
use alloc::vec::Vec;

use raven_libc_abi::errno::Errno;
use raven_libc_abi::errno::{EINVAL, ENOMEM};

/// Ownership metadata for one environment entry.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
struct EntryMeta {
    /// The bytes were allocated by `setenv` and may be reused in place.
    owned: bool,
    /// The value area of an owned entry. FreeBSD `__setenv` reuses an entry whose `valueSize`
    /// is at least the new value length.
    capacity: usize,
    /// The complete allocation this entry points into. A reused entry may expose only a prefix
    /// after its value shrinks, but the full slice keeps the remaining capacity addressable.
    allocation: &'static [u8],
}

impl EntryMeta {
    /// An entry adopted from the program or stored by `putenv` belongs to someone else.
    const fn borrowed(text: &'static [u8]) -> Self {
        Self {
            owned: false,
            capacity: 0,
            allocation: text,
        }
    }
}

/// A new `"NAME=value\0"` buffer owned by a mutation until the array is published.
///
/// FreeBSD `__setenv` allocates the new variable before `__rebuild_environ`; a failed rebuild
/// must release that allocation. The guard gives the same cleanup without leaking the bytes.
#[cfg_attr(test, derive(Debug))]
pub struct StagedEntry {
    text: Box<[u8]>,
}

impl StagedEntry {
    fn new(name: &[u8], value: &[u8]) -> Result<Self, Errno> {
        Ok(Self {
            text: make_buffer(name, value)?,
        })
    }

    /// The bytes the published array will point at.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.text
    }

    /// Leak the staged bytes into the process-lifetime environment storage.
    #[must_use]
    pub fn commit(self) -> &'static [u8] {
        Box::leak(self.text)
    }
}

/// What one `setenv` has to do, decided before any copy or array publication.
#[cfg_attr(test, derive(Debug))]
pub enum SetenvPlan {
    /// The table already holds this name/value; no allocation and no publication.
    Unchanged,
    /// An owned entry has room; the shell writes the value in place.
    Reuse {
        /// Entry index to rewrite.
        index: usize,
    },
    /// A new entry is needed; the array must be published after a successful commit.
    Publish {
        /// The entry to replace, or `None` to append.
        replace: Option<usize>,
        /// The allocation that becomes the new entry.
        staged: StagedEntry,
    },
}

/// The process environment as a list of NUL-terminated `"NAME=value"` strings.
#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct EnvTable {
    entries: Vec<&'static [u8]>,
    meta: Vec<EntryMeta>,
    generation: u64,
}

impl EnvTable {
    /// An empty table; the shell adopts the kernel-provided `environ` with [`Self::adopt_initial`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            meta: Vec::new(),
            generation: 0,
        }
    }

    /// A checked copy for the copy-on-write mutation path.
    ///
    /// # Errors
    ///
    /// `ENOMEM` when the entry list cannot be allocated. The donor's `__getenvslot` grows its
    /// array with a checked allocation and reports failure instead of aborting.
    pub fn try_clone(&self) -> Result<Self, Errno> {
        let mut entries: Vec<&'static [u8]> = Vec::new();
        entries
            .try_reserve_exact(self.entries.len())
            .map_err(|_| errno(ENOMEM))?;
        entries.extend_from_slice(&self.entries);
        let mut meta: Vec<EntryMeta> = Vec::new();
        meta.try_reserve_exact(self.meta.len())
            .map_err(|_| errno(ENOMEM))?;
        meta.extend_from_slice(&self.meta);
        Ok(Self {
            entries,
            meta,
            generation: self.generation,
        })
    }

    /// Copy the initial environment list (not the bytes) into the table.
    pub fn adopt_initial(&mut self, strings: &[&'static [u8]]) {
        self.entries.clear();
        self.entries.extend_from_slice(strings);
        self.meta.clear();
        self.meta
            .extend(strings.iter().map(|text| EntryMeta::borrowed(text)));
        self.generation = self.generation.wrapping_add(1);
    }

    /// Replace the list with an already-built one, without copying it again.
    ///
    /// The shell scans a program-assigned `environ` into an owned list and hands it over here.
    pub fn adopt_prepared(&mut self, strings: Vec<&'static [u8]>) {
        self.meta.clear();
        self.meta
            .extend(strings.iter().map(|text| EntryMeta::borrowed(text)));
        self.entries = strings;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Replace the list after the program assigned `environ = other`.
    pub fn reload(&mut self, strings: &[&'static [u8]]) {
        self.adopt_initial(strings);
    }

    /// The published `environ` array.
    #[must_use]
    pub fn as_slice(&self) -> &[&'static [u8]] {
        &self.entries
    }

    /// Bumped on every change.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the table is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `getenv`: the value slice without its NUL, or `None`.
    #[must_use]
    pub fn getenv(&self, name: &[u8]) -> Option<&'static [u8]> {
        let name = valid_name(name)?;
        self.find(name)
    }

    /// `getenv_r`: copy the value and its NUL into `buf`; returns the value length.
    ///
    /// # Errors
    ///
    /// `ERANGE` when `buf` cannot hold the value and its NUL, `ENOENT` for an invalid or absent
    /// name. The shell returns 0 on success.
    pub fn getenv_r(&self, name: &[u8], buf: &mut [u8]) -> Result<usize, Errno> {
        let Some(name) = valid_name(name) else {
            return Err(errno(raven_libc_abi::errno::ENOENT));
        };
        let Some(value) = self.find(name) else {
            return Err(errno(raven_libc_abi::errno::ENOENT));
        };
        let needed = value.len().wrapping_add(1);
        if buf.len() < needed {
            return Err(errno(raven_libc_abi::errno::ERANGE));
        }
        if let Some(slot) = buf.get_mut(..value.len()) {
            slot.copy_from_slice(value);
        }
        if let Some(slot) = buf.get_mut(value.len()) {
            *slot = 0;
        }
        Ok(value.len())
    }

    /// `setenv`.
    ///
    /// # Errors
    ///
    /// `EINVAL` for an empty name or one containing `=`, `ENOMEM` when the new string cannot be
    /// allocated.
    pub fn setenv(&mut self, name: &[u8], value: &[u8], overwrite: bool) -> Result<(), Errno> {
        let name = valid_name(name).ok_or_else(|| errno(EINVAL))?;
        if let Some(index) = self.find_position(name) {
            if !overwrite {
                return Ok(());
            }
            let current = self.entries.get(index).and_then(|entry| entry_value(entry));
            if current == Some(value) {
                // FreeBSD `__setenv` reuses the active variable and does not rebuild `environ`;
                // an identical value is therefore neither allocated again nor republished.
                return Ok(());
            }
            let leaked = make_entry(name, value)?;
            if let Some(slot) = self.entries.get_mut(index) {
                *slot = leaked;
            }
            if let Some(slot) = self.meta.get_mut(index) {
                *slot = EntryMeta {
                    owned: true,
                    capacity: value.len(),
                    allocation: leaked,
                };
            }
            self.generation = self.generation.wrapping_add(1);
            return Ok(());
        }
        // Reserve both lists before allocating the string so a failed growth cannot retain it.
        self.entries.try_reserve(1).map_err(|_| errno(ENOMEM))?;
        self.meta.try_reserve(1).map_err(|_| errno(ENOMEM))?;
        let leaked = make_entry(name, value)?;
        self.entries.push(leaked);
        self.meta.push(EntryMeta {
            owned: true,
            capacity: value.len(),
            allocation: leaked,
        });
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }

    /// Decide a `setenv` without copying the table or the published array.
    ///
    /// This is the FreeBSD `__setenv` reuse decision: an unchanged value changes nothing, an
    /// owned entry with enough value space is rewritten in place, and only the remaining cases
    /// stage a new entry and publish a new array.
    ///
    /// # Errors
    ///
    /// `EINVAL` for an invalid name, `ENOMEM` when a staged string cannot be allocated.
    pub fn plan_setenv(
        &self,
        name: &[u8],
        value: &[u8],
        overwrite: bool,
    ) -> Result<SetenvPlan, Errno> {
        let name = valid_name(name).ok_or_else(|| errno(EINVAL))?;
        let Some(index) = self.find_position(name) else {
            return Ok(SetenvPlan::Publish {
                replace: None,
                staged: StagedEntry::new(name, value)?,
            });
        };
        if !overwrite {
            return Ok(SetenvPlan::Unchanged);
        }
        let current = self.entries.get(index).and_then(|entry| entry_value(entry));
        if current == Some(value) {
            return Ok(SetenvPlan::Unchanged);
        }
        let reusable = self
            .meta
            .get(index)
            .is_some_and(|meta| meta.owned && meta.capacity >= value.len());
        if reusable {
            return Ok(SetenvPlan::Reuse { index });
        }
        Ok(SetenvPlan::Publish {
            replace: Some(index),
            staged: StagedEntry::new(name, value)?,
        })
    }

    /// Reserve room for one appended entry before the array is published.
    ///
    /// # Errors
    ///
    /// `ENOMEM` when either table vector cannot grow.
    pub fn reserve_one(&mut self) -> Result<(), Errno> {
        self.entries.try_reserve(1).map_err(|_| errno(ENOMEM))?;
        self.meta.try_reserve(1).map_err(|_| errno(ENOMEM))?;
        Ok(())
    }

    /// Store a committed `setenv` entry after its array has been published successfully.
    pub fn commit_setenv(
        &mut self,
        replace: Option<usize>,
        entry: &'static [u8],
        value_len: usize,
    ) {
        let meta = EntryMeta {
            owned: true,
            capacity: value_len,
            allocation: entry,
        };
        match replace {
            Some(index) if index < self.entries.len() => {
                if let Some(slot) = self.entries.get_mut(index) {
                    *slot = entry;
                }
                if let Some(slot) = self.meta.get_mut(index) {
                    *slot = meta;
                }
            }
            _ => {
                self.entries.push(entry);
                self.meta.push(meta);
            }
        }
        self.generation = self.generation.wrapping_add(1);
    }

    /// Record that a reused entry now holds a shorter value.
    ///
    /// The allocated capacity is unchanged, so the entry remains reusable and the returned
    /// pointer keeps its address (its value bytes are the deliberate FreeBSD reuse lifetime).
    ///
    /// # Errors
    ///
    /// `EINVAL` when the index does not name a shorter view of an existing entry.
    pub fn resize_entry(&mut self, index: usize, length: usize) -> Result<(), Errno> {
        let Some(meta) = self.meta.get(index).copied() else {
            return Err(errno(EINVAL));
        };
        let Some(shorter) = meta.allocation.get(..length) else {
            return Err(errno(EINVAL));
        };
        if let Some(slot) = self.entries.get_mut(index) {
            *slot = shorter;
        }
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }

    /// Whether `unsetenv(name)` would change the table. Validates the name first.
    ///
    /// # Errors
    ///
    /// `EINVAL` for an empty name or one containing `=`.
    pub fn unsetenv_changes(&self, name: &[u8]) -> Result<bool, Errno> {
        let name = valid_name(name).ok_or_else(|| errno(EINVAL))?;
        Ok(self.find_position(name).is_some())
    }

    /// Whether `putenv(s)` would change the table. Validates the argument first.
    ///
    /// # Errors
    ///
    /// `EINVAL` for an empty or malformed argument.
    pub fn putenv_changes(&self, s: &'static [u8]) -> Result<bool, Errno> {
        let body = strip_nul(s);
        let Some(equal) = body.iter().position(|byte| *byte == b'=') else {
            let name = valid_name(body).ok_or_else(|| errno(EINVAL))?;
            return Ok(self.find_position(name).is_some());
        };
        if equal == 0 {
            return Err(errno(EINVAL));
        }
        let name = body.get(..equal).ok_or_else(|| errno(EINVAL))?;
        match self.find_position(name) {
            Some(index) => Ok(self.entries.get(index).copied() != Some(s)),
            None => Ok(true),
        }
    }

    /// `putenv`: store the caller's `'static` string, or remove the variable when `s` has no `=`
    /// (RD-26).
    ///
    /// # Errors
    ///
    /// `EINVAL` for an empty or malformed name.
    pub fn putenv(&mut self, s: &'static [u8]) -> Result<(), Errno> {
        let body = strip_nul(s);
        let Some(equal) = body.iter().position(|byte| *byte == b'=') else {
            // RavenBSD: putenv("NAME") removes NAME (RD-26, glibc behaviour).
            return self.unsetenv(body);
        };
        if equal == 0 {
            return Err(errno(EINVAL));
        }
        let name = match body.get(..equal) {
            Some(name) => name,
            None => return Err(errno(EINVAL)),
        };
        if let Some(index) = self.find_position(name) {
            if let Some(slot) = self.entries.get_mut(index) {
                *slot = s;
            }
            if let Some(slot) = self.meta.get_mut(index) {
                *slot = EntryMeta::borrowed(s);
            }
            self.generation = self.generation.wrapping_add(1);
            return Ok(());
        }
        self.entries.try_reserve(1).map_err(|_| errno(ENOMEM))?;
        self.meta.try_reserve(1).map_err(|_| errno(ENOMEM))?;
        self.entries.push(s);
        self.meta.push(EntryMeta::borrowed(s));
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }

    /// `unsetenv`: remove every entry with this name.
    ///
    /// # Errors
    ///
    /// `EINVAL` for an empty name or one containing `=`.
    pub fn unsetenv(&mut self, name: &[u8]) -> Result<(), Errno> {
        let name = valid_name(name).ok_or_else(|| errno(EINVAL))?;
        let before = self.entries.len();
        let mut index = 0usize;
        while index < self.entries.len() {
            let matches = self
                .entries
                .get(index)
                .is_some_and(|entry| entry_name(entry) == Some(name));
            if matches {
                self.entries.remove(index);
                self.meta.remove(index);
            } else {
                index = index.wrapping_add(1);
            }
        }
        if self.entries.len() != before {
            self.generation = self.generation.wrapping_add(1);
        }
        Ok(())
    }

    /// `clearenv`: forget the array, not the strings.
    pub fn clearenv(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        self.entries.clear();
        self.meta.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    fn find(&self, name: &[u8]) -> Option<&'static [u8]> {
        self.entries
            .iter()
            .find(|entry| entry_name(entry) == Some(name))
            .and_then(|entry| entry_value(entry))
    }

    fn find_position(&self, name: &[u8]) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry_name(entry) == Some(name))
    }
}

impl Default for EnvTable {
    fn default() -> Self {
        Self::new()
    }
}

/// A name is non-empty and contains no `=` (A-stdlib-14).
fn valid_name(name: &[u8]) -> Option<&[u8]> {
    if name.is_empty() || name.contains(&b'=') || name.contains(&0) {
        return None;
    }
    Some(name)
}

/// The NUL-free part of a `'static` environment string.
fn strip_nul(s: &[u8]) -> &[u8] {
    match s.iter().position(|byte| *byte == 0) {
        Some(end) => s.get(..end).unwrap_or(&[]),
        None => s,
    }
}

/// The name and value parts of a `"NAME=value\0"` entry, excluding the NUL.
#[must_use]
pub fn parts(entry: &'static [u8]) -> Option<(&'static [u8], &'static [u8])> {
    let equal = entry.iter().position(|byte| *byte == b'=')?;
    let name = entry.get(..equal)?;
    let rest = entry.get(equal.checked_add(1)?..)?;
    Some((name, strip_nul(rest)))
}

/// The name part of `"NAME=value\0"`.
fn entry_name(entry: &[u8]) -> Option<&[u8]> {
    let equal = entry.iter().position(|byte| *byte == b'=')?;
    entry.get(..equal)
}

/// The value part without the trailing NUL.
fn entry_value(entry: &'static [u8]) -> Option<&'static [u8]> {
    let equal = entry.iter().position(|byte| *byte == b'=')?;
    let rest = entry.get(equal.wrapping_add(1)..)?;
    Some(strip_nul(rest))
}

/// Allocate `"name=value\0"` without publishing it.
///
/// FreeBSD `__setenv` allocates the new variable before rebuilding `environ`; keeping the
/// buffer in a [`StagedEntry`] makes a failed rebuild release it instead of retaining it.
fn make_buffer(name: &[u8], value: &[u8]) -> Result<Box<[u8]>, Errno> {
    let length = name
        .len()
        .checked_add(value.len())
        .and_then(|sum| sum.checked_add(2))
        .ok_or_else(|| errno(ENOMEM))?;
    let mut buffer: Vec<u8> = Vec::new();
    buffer
        .try_reserve_exact(length)
        .map_err(|_| errno(ENOMEM))?;
    buffer.extend_from_slice(name);
    buffer.push(b'=');
    buffer.extend_from_slice(value);
    buffer.push(0);
    Ok(buffer.into_boxed_slice())
}

/// Allocate and leak `"name=value\0"` for the direct table API.
fn make_entry(name: &[u8], value: &[u8]) -> Result<&'static [u8], Errno> {
    Ok(Box::leak(make_buffer(name, value)?))
}

fn errno(value: i32) -> Errno {
    Errno(value as u16)
}

#[cfg(test)]
#[path = "table_ut.rs"]
mod tests;

// SPDX-License-Identifier: BSD-2-Clause AND BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
// Copyright (c) 2002 The NetBSD Foundation, Inc.  All rights reserved.
// Copyright (c) 2010 Ed Schouten <ed@FreeBSD.org>.  All rights reserved.
// Copyright (c) 1988, 1993 The Regents of the University of California.
// All rights reserved.
// NetBSD utmp/utmpx: contributed by Christos Zoulas.
//
// RavenBSD: transpiled from the permissive donors named in the K600 ticket:
//   netbsd:lib/libc/gen/utmp.c, utmpx.c @ 36eddebcc36cb0775aa2962005b9c05419a6ff01
//   netbsd:lib/libutil/login.c, logout.c, logwtmp.c @ 36eddebcc36cb0775aa2962005b9c05419a6ff01
//   freebsd:lib/libc/gen/getutxent.c, pututxline.c @ 133344405f532bd54ff3629a77d4c4e062f01fdb
// The donor record was `struct utmp`/`struct utmpx`; Raven ships its own fixed
// layouts in include/utmp.h and include/utmpx.h, so the algorithms keep the
// donor cursor, match and write order while the encoder/decoder below owns the
// shipped fields. A single flat record array is the Raven database format; the
// NetBSD SIGNATURE/version header record is not written because the shipped
// ABI has no SIGNATURE type and Raven has no older on-disk version to read.
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions are met:
// 1. Redistributions of source code must retain the above copyright notice,
//    this list of conditions and the following disclaimer.
// 2. Redistributions in binary form must reproduce the above copyright notice,
//    this list of conditions and the following disclaimer in the documentation
//    and/or other materials provided with the distribution.
//
// THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
// AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
// ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE
// LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
// CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
// SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
// INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
// CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
// ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
// POSSIBILITY OF SUCH DAMAGE.
//
// NetBSD libutil login.c, logout.c and logwtmp.c additionally require:
// 3. Neither the name of the University nor the names of its contributors
//    may be used to endorse or promote products derived from this software
//    without specific prior written permission.
//
// THIS SOFTWARE IS PROVIDED BY THE REGENTS AND CONTRIBUTORS ``AS IS'' AND
// ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
// ARE DISCLAIMED. IN NO EVENT SHALL THE REGENTS OR CONTRIBUTORS BE LIABLE
// FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
// DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
// OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
// HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
// LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
// OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
// SUCH DAMAGE.

//! The real `utmp`/`wtmp`/`utmpx` file backend.
//!
//! The fixed records are the shipped C layouts: `struct utmp` is 384 bytes and
//! `struct utmpx` is 400 bytes on every Raven target (time_t is 64-bit in
//! `bits/alltypes.h`). [`Utmp`] and [`Utmpx`] are the `#[repr(C)]` mirror the
//! C-ABI shell passes by pointer; the encoder writes the same bytes to the
//! database. The iteration, match, update-in-place, append, erase and lock
//! order follows the NetBSD and FreeBSD donors named above.

#![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)] // direct donor transliteration: every index is bounded by the fixed record size

use alloc::vec::Vec;
use core::cmp::min;

use raven_libc_abi::errno::{EACCES, EFTYPE, EINVAL, ENOENT, Errno};

use crate::seams::UtmpIo;

/// `UT_LINESIZE` in `include/utmp.h`.
pub const UT_LINESIZE: usize = 32;
/// `UT_NAMESIZE` in `include/utmp.h`.
pub const UT_NAMESIZE: usize = 32;
/// `UT_HOSTSIZE` in `include/utmp.h`.
pub const UT_HOSTSIZE: usize = 256;
/// `MAXPATHLEN` (the donor `utfile` buffer size).
pub const MAXPATHLEN: usize = 1024;
/// `sizeof(struct utmp)`.
pub const UTMP_SIZE: usize = 384;
/// `sizeof(struct utmpx)`.
pub const UTMPX_SIZE: usize = 400;

/// The default legacy database (`_PATH_UTMP`).
pub const PATH_UTMP: &[u8] = b"/var/run/utmp";
/// The default accounting database (`_PATH_WTMP`).
pub const PATH_WTMP: &[u8] = b"/var/log/wtmp";
/// The default classic lastlog file (`_PATH_LASTLOG`).
pub const PATH_LASTLOG: &[u8] = b"/var/log/lastlog";
/// The default extended active database (`_PATH_UTX_ACTIVE`).
pub const PATH_UTMPX: &[u8] = b"/var/run/utmpx";
/// The default extended last-login database (`_PATH_UTX_LASTLOGIN`).
pub const PATH_UTX_LASTLOGIN: &[u8] = b"/var/log/lastlogx";
/// The default extended accounting database (`_PATH_UTX_LOG`).
pub const PATH_UTX_LOG: &[u8] = b"/var/log/wtmpx";

/// `EMPTY`.
pub const EMPTY: i16 = 0;
/// `RUN_LVL`.
pub const RUN_LVL: i16 = 1;
/// `BOOT_TIME`.
pub const BOOT_TIME: i16 = 2;
/// `NEW_TIME`.
pub const NEW_TIME: i16 = 3;
/// `OLD_TIME`.
pub const OLD_TIME: i16 = 4;
/// `INIT_PROCESS`.
pub const INIT_PROCESS: i16 = 5;
/// `LOGIN_PROCESS`.
pub const LOGIN_PROCESS: i16 = 6;
/// `USER_PROCESS`.
pub const USER_PROCESS: i16 = 7;
/// `DEAD_PROCESS`.
pub const DEAD_PROCESS: i16 = 8;
/// `ACCOUNTING`.
pub const ACCOUNTING: i16 = 9;

/// The extended active-sessions database.
pub const UTXDB_ACTIVE: i32 = 0;
/// The extended last-login database.
pub const UTXDB_LASTLOGIN: i32 = 1;
/// The extended login-log database.
pub const UTXDB_LOG: i32 = 2;

fn errno(value: i32) -> Errno {
    Errno(value as u16)
}

/// `struct exit_status`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExitStatus {
    /// `e_termination`.
    pub e_termination: i16,
    /// `e_exit`.
    pub e_exit: i16,
}

/// The legacy 32-bit `struct utmp` time pair.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UtmpTimeval {
    /// Seconds.
    pub tv_sec: i32,
    /// Microseconds.
    pub tv_usec: i32,
}

/// `struct utmp` (`include/utmp.h`), 384 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Utmp {
    /// `ut_type`.
    pub ut_type: i16,
    /// `ut_pid`.
    pub ut_pid: i32,
    /// `ut_line`.
    pub ut_line: [u8; UT_LINESIZE],
    /// `ut_id`.
    pub ut_id: [u8; 4],
    /// `ut_user` (alias `ut_name`).
    pub ut_user: [u8; UT_NAMESIZE],
    /// `ut_host`.
    pub ut_host: [u8; UT_HOSTSIZE],
    /// `ut_exit`.
    pub ut_exit: ExitStatus,
    /// `ut_session`.
    pub ut_session: i32,
    /// `ut_tv`.
    pub ut_tv: UtmpTimeval,
    /// `ut_addr_v6`.
    pub ut_addr_v6: [i32; 4],
    /// `__utmp_reserved`.
    pub reserved: [u8; 20],
}

/// `struct utmpx` (`include/utmpx.h`), 400 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Utmpx {
    /// `ut_type`.
    pub ut_type: i16,
    /// `__ut_pad1`.
    pub pad1: i16,
    /// `ut_pid`.
    pub ut_pid: i32,
    /// `ut_line`.
    pub ut_line: [u8; 32],
    /// `ut_id`.
    pub ut_id: [u8; 4],
    /// `ut_user` (alias `ut_name`).
    pub ut_user: [u8; 32],
    /// `ut_host`.
    pub ut_host: [u8; 256],
    /// `ut_exit`.
    pub ut_exit: ExitStatus,
    /// `ut_session`.
    pub ut_session: i32,
    /// `__ut_pad2`.
    pub pad2: i32,
    /// `ut_tv`.
    pub ut_tv: [i64; 2],
    /// `ut_addr_v6`.
    pub ut_addr_v6: [u32; 4],
    /// `__unused`.
    pub reserved: [u8; 20],
}

const _: () = assert!(core::mem::size_of::<Utmp>() == UTMP_SIZE);
const _: () = assert!(core::mem::size_of::<Utmpx>() == UTMPX_SIZE);
const _: () = assert!(core::mem::align_of::<Utmpx>() == 8);

impl Default for Utmp {
    fn default() -> Self {
        Self {
            ut_type: 0,
            ut_pid: 0,
            ut_line: [0; UT_LINESIZE],
            ut_id: [0; 4],
            ut_user: [0; UT_NAMESIZE],
            ut_host: [0; UT_HOSTSIZE],
            ut_exit: ExitStatus::default(),
            ut_session: 0,
            ut_tv: UtmpTimeval::default(),
            ut_addr_v6: [0; 4],
            reserved: [0; 20],
        }
    }
}

impl Default for Utmpx {
    fn default() -> Self {
        Self {
            ut_type: 0,
            pad1: 0,
            ut_pid: 0,
            ut_line: [0; 32],
            ut_id: [0; 4],
            ut_user: [0; 32],
            ut_host: [0; 256],
            ut_exit: ExitStatus::default(),
            ut_session: 0,
            pad2: 0,
            ut_tv: [0; 2],
            ut_addr_v6: [0; 4],
            reserved: [0; 20],
        }
    }
}

fn put(out: &mut [u8], at: usize, bytes: &[u8]) {
    out[at..at + bytes.len()].copy_from_slice(bytes);
}

fn get<const N: usize>(data: &[u8], at: usize) -> [u8; N] {
    let mut slot = [0u8; N];
    slot.copy_from_slice(&data[at..at + N]);
    slot
}

fn i16_at(data: &[u8], at: usize) -> i16 {
    i16::from_ne_bytes(get::<2>(data, at))
}

fn i32_at(data: &[u8], at: usize) -> i32 {
    i32::from_ne_bytes(get::<4>(data, at))
}

fn i64_at(data: &[u8], at: usize) -> i64 {
    i64::from_ne_bytes(get::<8>(data, at))
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes(get::<4>(data, at))
}

fn bytes_at<const N: usize>(data: &[u8], at: usize) -> [u8; N] {
    get::<N>(data, at)
}

impl Utmp {
    /// The shipped record size.
    pub const SIZE: usize = UTMP_SIZE;

    /// Encode the record in the shipped layout.
    #[must_use]
    pub fn encode(&self) -> [u8; UTMP_SIZE] {
        let mut out = [0u8; UTMP_SIZE];
        put(&mut out, 0, &self.ut_type.to_ne_bytes());
        put(&mut out, 4, &self.ut_pid.to_ne_bytes());
        put(&mut out, 8, &self.ut_line);
        put(&mut out, 40, &self.ut_id);
        put(&mut out, 44, &self.ut_user);
        put(&mut out, 76, &self.ut_host);
        put(&mut out, 332, &self.ut_exit.e_termination.to_ne_bytes());
        put(&mut out, 334, &self.ut_exit.e_exit.to_ne_bytes());
        put(&mut out, 336, &self.ut_session.to_ne_bytes());
        put(&mut out, 340, &self.ut_tv.tv_sec.to_ne_bytes());
        put(&mut out, 344, &self.ut_tv.tv_usec.to_ne_bytes());
        for (index, value) in self.ut_addr_v6.iter().enumerate() {
            put(&mut out, 348 + index * 4, &value.to_ne_bytes());
        }
        put(&mut out, 364, &self.reserved);
        out
    }

    /// Decode a full record, or `None` when the input is short.
    #[must_use]
    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < UTMP_SIZE {
            return None;
        }
        let mut record = Utmp {
            ut_type: i16_at(data, 0),
            ut_pid: i32_at(data, 4),
            ut_line: bytes_at(data, 8),
            ut_id: bytes_at(data, 40),
            ut_user: bytes_at(data, 44),
            ut_host: bytes_at(data, 76),
            ut_exit: ExitStatus {
                e_termination: i16_at(data, 332),
                e_exit: i16_at(data, 334),
            },
            ut_session: i32_at(data, 336),
            ut_tv: UtmpTimeval {
                tv_sec: i32_at(data, 340),
                tv_usec: i32_at(data, 344),
            },
            ut_addr_v6: [0; 4],
            reserved: bytes_at(data, 364),
        };
        for (index, slot) in record.ut_addr_v6.iter_mut().enumerate() {
            *slot = i32_at(data, 348 + index * 4);
        }
        Some(record)
    }

    /// A zero record with the given type.
    #[must_use]
    pub fn with_type(ut_type: i16) -> Self {
        Utmp {
            ut_type,
            ..Utmp::default()
        }
    }
}

impl Utmpx {
    /// The shipped record size.
    pub const SIZE: usize = UTMPX_SIZE;

    /// Encode the record in the shipped layout.
    #[must_use]
    pub fn encode(&self) -> [u8; UTMPX_SIZE] {
        let mut out = [0u8; UTMPX_SIZE];
        put(&mut out, 0, &self.ut_type.to_ne_bytes());
        put(&mut out, 2, &self.pad1.to_ne_bytes());
        put(&mut out, 4, &self.ut_pid.to_ne_bytes());
        put(&mut out, 8, &self.ut_line);
        put(&mut out, 40, &self.ut_id);
        put(&mut out, 44, &self.ut_user);
        put(&mut out, 76, &self.ut_host);
        put(&mut out, 332, &self.ut_exit.e_termination.to_ne_bytes());
        put(&mut out, 334, &self.ut_exit.e_exit.to_ne_bytes());
        put(&mut out, 336, &self.ut_session.to_ne_bytes());
        put(&mut out, 340, &self.pad2.to_ne_bytes());
        put(&mut out, 344, &self.ut_tv[0].to_ne_bytes());
        put(&mut out, 352, &self.ut_tv[1].to_ne_bytes());
        for (index, value) in self.ut_addr_v6.iter().enumerate() {
            put(&mut out, 360 + index * 4, &value.to_ne_bytes());
        }
        put(&mut out, 376, &self.reserved);
        out
    }

    /// Decode a full record, or `None` when the input is short.
    #[must_use]
    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < UTMPX_SIZE {
            return None;
        }
        let mut record = Utmpx {
            ut_type: i16_at(data, 0),
            pad1: i16_at(data, 2),
            ut_pid: i32_at(data, 4),
            ut_line: bytes_at(data, 8),
            ut_id: bytes_at(data, 40),
            ut_user: bytes_at(data, 44),
            ut_host: bytes_at(data, 76),
            ut_exit: ExitStatus {
                e_termination: i16_at(data, 332),
                e_exit: i16_at(data, 334),
            },
            ut_session: i32_at(data, 336),
            pad2: i32_at(data, 340),
            ut_tv: [i64_at(data, 344), i64_at(data, 352)],
            ut_addr_v6: [0; 4],
            reserved: bytes_at(data, 376),
        };
        for (index, slot) in record.ut_addr_v6.iter_mut().enumerate() {
            *slot = u32_at(data, 360 + index * 4);
        }
        Some(record)
    }

    /// A zero record with the given type.
    #[must_use]
    pub fn with_type(ut_type: i16) -> Self {
        Utmpx {
            ut_type,
            ..Utmpx::default()
        }
    }
}

/// Copy a caller string into a fixed field (the donor `strncpy` truncation).
pub fn copy_field(out: &mut [u8], value: &[u8]) {
    out.fill(0);
    let length = min(out.len(), value.len());
    out[..length].copy_from_slice(&value[..length]);
}

fn cstr_eq(field: &[u8], value: &[u8]) -> bool {
    let length = min(field.len(), value.len());
    if field[..length] != value[..length] {
        return false;
    }
    if value.len() < field.len() {
        field[value.len()] == 0
    } else {
        true
    }
}

fn id_eq(left: &[u8; 4], right: &[u8; 4]) -> bool {
    left == right
}

fn is_session(ut_type: i16) -> bool {
    matches!(
        ut_type,
        INIT_PROCESS | LOGIN_PROCESS | USER_PROCESS | DEAD_PROCESS
    )
}

fn legacy_matches_id(current: &Utmp, id: &Utmp) -> bool {
    if current.ut_type == EMPTY {
        return false;
    }
    match id.ut_type {
        EMPTY => false,
        RUN_LVL | BOOT_TIME | OLD_TIME | NEW_TIME => current.ut_type == id.ut_type,
        INIT_PROCESS | LOGIN_PROCESS | USER_PROCESS | DEAD_PROCESS => {
            is_session(current.ut_type) && id_eq(&current.ut_id, &id.ut_id)
        }
        _ => false,
    }
}

/// The legacy `setutent`/`getutent` stream.
pub struct LegacyUtmp {
    /// The selected database (`utmpname`).
    pub path: Vec<u8>,
    fd: Option<i32>,
    offset: u64,
    current: Utmp,
    valid: bool,
}

impl Default for LegacyUtmp {
    fn default() -> Self {
        Self {
            path: PATH_UTMP.to_vec(),
            fd: None,
            offset: 0,
            current: Utmp::default(),
            valid: false,
        }
    }
}

impl LegacyUtmp {
    /// A stream on `_PATH_UTMP`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The current record, valid after a successful read.
    #[must_use]
    pub fn current(&self) -> &Utmp {
        &self.current
    }

    /// `utmpname`: reject a name that overflows the buffer or ends in `x`.
    pub fn set_name<I: UtmpIo>(&mut self, io: &mut I, name: &[u8]) -> bool {
        if name.len() >= MAXPATHLEN || name.last() == Some(&b'x') {
            return false;
        }
        self.path.clear();
        self.path.extend_from_slice(name);
        self.end(io);
        true
    }

    /// `setutent`: rewind the selected stream.
    pub fn setutent(&mut self) {
        self.offset = 0;
        self.valid = false;
    }

    /// `endutent`: close the selected stream.
    pub fn end<I: UtmpIo>(&mut self, io: &mut I) {
        if let Some(fd) = self.fd.take() {
            io.close(fd);
        }
        self.offset = 0;
        self.valid = false;
        self.current = Utmp::default();
    }

    fn open_read<I: UtmpIo>(&mut self, io: &mut I) -> Result<bool, Errno> {
        if self.fd.is_some() {
            return Ok(true);
        }
        let fd = io.open(&self.path, true, false, false, false)?;
        let size = match io.size(fd) {
            Ok(size) => size,
            Err(error) => {
                io.close(fd);
                return Err(error);
            }
        };
        if size % UTMP_SIZE as u64 != 0 {
            io.close(fd);
            return Ok(false);
        }
        self.fd = Some(fd);
        self.offset = 0;
        Ok(true)
    }

    /// `getutent`.
    pub fn getutent<I: UtmpIo>(&mut self, io: &mut I) -> Result<Option<&Utmp>, Errno> {
        if !self.open_read(io)? {
            return Ok(None);
        }
        let Some(fd) = self.fd else {
            return Ok(None);
        };
        let mut buffer = [0u8; UTMP_SIZE];
        let count = io.read_at(fd, self.offset, &mut buffer)?;
        if count != UTMP_SIZE {
            self.valid = false;
            self.current = Utmp::default();
            return Ok(None);
        }
        self.offset += UTMP_SIZE as u64;
        match Utmp::decode(&buffer) {
            Some(record) => {
                self.current = record;
                self.valid = true;
                Ok(Some(&self.current))
            }
            None => {
                self.valid = false;
                Ok(None)
            }
        }
    }

    /// `getutid`: the legacy spelling over the same match rules as `getutxid`.
    pub fn getutid<I: UtmpIo>(&mut self, io: &mut I, id: &Utmp) -> Result<Option<&Utmp>, Errno> {
        if id.ut_type == EMPTY {
            return Ok(None);
        }
        loop {
            if self.valid && legacy_matches_id(&self.current, id) {
                return Ok(Some(&self.current));
            }
            if self.getutent(io)?.is_none() {
                return Ok(None);
            }
        }
    }

    /// `getutline`: the legacy spelling over the same match rules as `getutxline`.
    pub fn getutline<I: UtmpIo>(
        &mut self,
        io: &mut I,
        line: &Utmp,
    ) -> Result<Option<&Utmp>, Errno> {
        loop {
            if self.valid
                && matches!(self.current.ut_type, LOGIN_PROCESS | USER_PROCESS)
                && cstr_eq(&self.current.ut_line, &line.ut_line)
            {
                return Ok(Some(&self.current));
            }
            if self.getutent(io)?.is_none() {
                return Ok(None);
            }
        }
    }

    /// `pututline`: update the record with the same `ut_id`, else append.
    pub fn pututline<I: UtmpIo>(&mut self, io: &mut I, record: &Utmp) -> Result<&Utmp, Errno> {
        let fd = io.open(&self.path, true, true, true, false)?;
        if let Err(error) = io.lock(fd) {
            io.close(fd);
            return Err(error);
        }
        let size = match io.size(fd) {
            Ok(size) => size,
            Err(error) => {
                io.close(fd);
                return Err(error);
            }
        };
        if size % UTMP_SIZE as u64 != 0 {
            io.close(fd);
            return Err(errno(EFTYPE));
        }
        let target = match self.find_slot(io, fd, size, record) {
            Ok(slot) => slot,
            Err(error) => {
                io.close(fd);
                return Err(error);
            }
        };
        let encoded = record.encode();
        let written = io.write_at(fd, target, &encoded);
        let unlocked = io.unlock(fd);
        let synced = io.sync(fd);
        io.close(fd);
        if written? != UTMP_SIZE {
            return Err(errno(EINVAL));
        }
        unlocked?;
        synced?;
        self.current = *record;
        self.valid = true;
        Ok(&self.current)
    }

    fn find_slot<I: UtmpIo>(
        &self,
        io: &mut I,
        fd: i32,
        size: u64,
        record: &Utmp,
    ) -> Result<u64, Errno> {
        let mut offset = 0u64;
        let mut partial: Option<u64> = None;
        while offset + UTMP_SIZE as u64 <= size {
            let mut buffer = [0u8; UTMP_SIZE];
            let count = io.read_at(fd, offset, &mut buffer)?;
            if count != UTMP_SIZE {
                break;
            }
            let Some(candidate) = Utmp::decode(&buffer) else {
                break;
            };
            if is_session(candidate.ut_type) {
                if id_eq(&candidate.ut_id, &record.ut_id) {
                    return Ok(offset);
                }
                if candidate.ut_type == DEAD_PROCESS && partial.is_none() {
                    partial = Some(offset);
                }
            } else if candidate.ut_type != BOOT_TIME && partial.is_none() {
                partial = Some(offset);
            }
            offset += UTMP_SIZE as u64;
        }
        Ok(partial.unwrap_or(size))
    }
}

/// The extended `utmpx` database and its stream.
pub struct UtmpxDb {
    /// The selected database.
    pub path: Vec<u8>,
    /// The selected database kind.
    pub utxdb: i32,
    fd: Option<i32>,
    offset: u64,
    current: Utmpx,
    valid: bool,
}

impl Default for UtmpxDb {
    fn default() -> Self {
        Self {
            path: PATH_UTMPX.to_vec(),
            utxdb: UTXDB_ACTIVE,
            fd: None,
            offset: 0,
            current: Utmpx::default(),
            valid: false,
        }
    }
}

impl UtmpxDb {
    /// A stream on `_PATH_UTX_ACTIVE`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The current record, valid after a successful read.
    #[must_use]
    pub fn current(&self) -> &Utmpx {
        &self.current
    }

    /// `utmpxname`: the name must end in `x` (the utmpx spelling).
    pub fn set_name<I: UtmpIo>(&mut self, io: &mut I, name: &[u8]) -> bool {
        if name.len() >= MAXPATHLEN || name.last() != Some(&b'x') {
            return false;
        }
        self.path.clear();
        self.path.extend_from_slice(name);
        self.end(io);
        true
    }

    /// `setutxdb`: select the database, validating the donor record size.
    pub fn setutxdb<I: UtmpIo>(
        &mut self,
        io: &mut I,
        db: i32,
        file: Option<&[u8]>,
    ) -> Result<(), Errno> {
        let default = match db {
            UTXDB_ACTIVE => PATH_UTMPX,
            UTXDB_LASTLOGIN => PATH_UTX_LASTLOGIN,
            UTXDB_LOG => PATH_UTX_LOG,
            _ => return Err(errno(EINVAL)),
        };
        let path = file.unwrap_or(default);
        if path.len() >= MAXPATHLEN {
            return Err(errno(EINVAL));
        }
        self.end(io);
        self.path.clear();
        self.path.extend_from_slice(path);
        self.utxdb = db;
        if db != UTXDB_LOG {
            let fd = io.open(&self.path, true, false, false, false)?;
            let size = match io.size(fd) {
                Ok(size) => size,
                Err(error) => {
                    io.close(fd);
                    return Err(error);
                }
            };
            io.close(fd);
            if size % UTMPX_SIZE as u64 != 0 {
                return Err(errno(EFTYPE));
            }
        }
        Ok(())
    }

    /// `setutxent`: rewind the selected stream.
    pub fn setutxent(&mut self) {
        self.offset = 0;
        self.valid = false;
    }

    /// `endutxent`: close the selected stream.
    pub fn end<I: UtmpIo>(&mut self, io: &mut I) {
        if let Some(fd) = self.fd.take() {
            io.close(fd);
        }
        self.offset = 0;
        self.valid = false;
        self.current = Utmpx::default();
    }

    fn advance<I: UtmpIo>(&mut self, io: &mut I) -> Result<bool, Errno> {
        if self.fd.is_none() {
            let fd = match io.open(&self.path, true, false, false, false) {
                Ok(fd) => fd,
                Err(error) => {
                    self.valid = false;
                    return Err(error);
                }
            };
            let size = match io.size(fd) {
                Ok(size) => size,
                Err(error) => {
                    io.close(fd);
                    self.valid = false;
                    return Err(error);
                }
            };
            if size % UTMPX_SIZE as u64 != 0 {
                io.close(fd);
                self.valid = false;
                return Err(errno(EFTYPE));
            }
            self.fd = Some(fd);
            self.offset = 0;
        }
        let Some(fd) = self.fd else {
            return Ok(false);
        };
        let mut buffer = [0u8; UTMPX_SIZE];
        let count = io.read_at(fd, self.offset, &mut buffer)?;
        if count != UTMPX_SIZE {
            self.valid = false;
            self.current = Utmpx::default();
            return Ok(false);
        }
        self.offset += UTMPX_SIZE as u64;
        match Utmpx::decode(&buffer) {
            Some(record) => {
                self.current = record;
                self.valid = true;
                Ok(true)
            }
            None => {
                self.valid = false;
                Ok(false)
            }
        }
    }

    /// `getutxent`.
    pub fn getutxent<I: UtmpIo>(&mut self, io: &mut I) -> Result<Option<&Utmpx>, Errno> {
        if self.advance(io)? {
            Ok(Some(&self.current))
        } else {
            Ok(None)
        }
    }

    /// `getutxid`.
    pub fn getutxid<I: UtmpIo>(&mut self, io: &mut I, id: &Utmpx) -> Result<Option<&Utmpx>, Errno> {
        if id.ut_type == EMPTY {
            return Ok(None);
        }
        loop {
            if self.valid && self.matches_id(id) {
                return Ok(Some(&self.current));
            }
            if !self.advance(io)? {
                return Ok(None);
            }
        }
    }

    fn matches_id(&self, id: &Utmpx) -> bool {
        if self.current.ut_type == EMPTY {
            return false;
        }
        match id.ut_type {
            EMPTY => false,
            RUN_LVL | BOOT_TIME | OLD_TIME | NEW_TIME => self.current.ut_type == id.ut_type,
            INIT_PROCESS | LOGIN_PROCESS | USER_PROCESS | DEAD_PROCESS => {
                is_session(self.current.ut_type) && id_eq(&self.current.ut_id, &id.ut_id)
            }
            _ => false,
        }
    }

    /// `getutxline`.
    pub fn getutxline<I: UtmpIo>(
        &mut self,
        io: &mut I,
        line: &Utmpx,
    ) -> Result<Option<&Utmpx>, Errno> {
        loop {
            if self.valid
                && matches!(self.current.ut_type, LOGIN_PROCESS | USER_PROCESS)
                && cstr_eq(&self.current.ut_line, &line.ut_line)
            {
                return Ok(Some(&self.current));
            }
            if !self.advance(io)? {
                return Ok(None);
            }
        }
    }

    /// `getutxuser`.
    pub fn getutxuser<I: UtmpIo>(
        &mut self,
        io: &mut I,
        user: &[u8],
    ) -> Result<Option<&Utmpx>, Errno> {
        loop {
            if self.valid
                && self.current.ut_type == USER_PROCESS
                && cstr_eq(&self.current.ut_user, user)
            {
                return Ok(Some(&self.current));
            }
            if !self.advance(io)? {
                return Ok(None);
            }
        }
    }

    /// `pututxline`: update the record with the same `ut_id`, else append.
    pub fn pututxline<I: UtmpIo>(&mut self, io: &mut I, record: &Utmpx) -> Result<&Utmpx, Errno> {
        let fd = io.open(&self.path, true, true, true, false)?;
        if let Err(error) = io.lock(fd) {
            io.close(fd);
            return Err(error);
        }
        let size = match io.size(fd) {
            Ok(size) => size,
            Err(error) => {
                io.close(fd);
                return Err(error);
            }
        };
        if size % UTMPX_SIZE as u64 != 0 {
            io.close(fd);
            return Err(errno(EFTYPE));
        }
        let target = match self.find_slot(io, fd, size, record) {
            Ok(slot) => slot,
            Err(error) => {
                io.close(fd);
                return Err(error);
            }
        };
        let encoded = record.encode();
        let written = io.write_at(fd, target, &encoded);
        let unlocked = io.unlock(fd);
        let synced = io.sync(fd);
        io.close(fd);
        if written? != UTMPX_SIZE {
            return Err(errno(EINVAL));
        }
        unlocked?;
        synced?;
        self.current = *record;
        self.valid = true;
        Ok(&self.current)
    }

    fn find_slot<I: UtmpIo>(
        &self,
        io: &mut I,
        fd: i32,
        size: u64,
        record: &Utmpx,
    ) -> Result<u64, Errno> {
        let mut offset = 0u64;
        let mut partial: Option<u64> = None;
        while offset + UTMPX_SIZE as u64 <= size {
            let mut buffer = [0u8; UTMPX_SIZE];
            let count = io.read_at(fd, offset, &mut buffer)?;
            if count != UTMPX_SIZE {
                break;
            }
            let Some(candidate) = Utmpx::decode(&buffer) else {
                break;
            };
            if is_session(candidate.ut_type) {
                if id_eq(&candidate.ut_id, &record.ut_id) {
                    return Ok(offset);
                }
                if candidate.ut_type == DEAD_PROCESS && partial.is_none() {
                    partial = Some(offset);
                }
            } else if candidate.ut_type != BOOT_TIME && partial.is_none() {
                partial = Some(offset);
            }
            offset += UTMPX_SIZE as u64;
        }
        Ok(partial.unwrap_or(size))
    }
}

/// The process identity the Raven utmp ABI stores in `ut_pid`.
///
/// NetBSD `lib/libutil/logwtmp.c` writes its legacy `struct utmp`, which has no
/// type or pid field. Raven ships the Linux record layout, where a wtmp login is
/// `USER_PROCESS` with the writing process id, so the backend asks its I/O seam
/// for the caller pid.
pub trait UtmpCaller {
    /// The pid of the process writing the record.
    fn caller_pid(&mut self) -> i32;
}

/// The two database streams the C API selects (`fp`/`ut` in the donors).
pub struct UtmpDb {
    /// The legacy `utmp` stream.
    pub legacy: LegacyUtmp,
    /// The extended `utmpx` stream.
    pub utmpx: UtmpxDb,
}

impl Default for UtmpDb {
    fn default() -> Self {
        Self {
            legacy: LegacyUtmp::new(),
            utmpx: UtmpxDb::new(),
        }
    }
}

impl UtmpDb {
    /// Empty state on the default paths.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `login`: write the record to `_PATH_UTMP`, then append it to `_PATH_WTMP`.
    ///
    /// NetBSD `lib/libutil/login.c` writes at `ttyslot() * sizeof(utmp)`. Raven
    /// has no `ttyslot(3)`, so the same record is placed by `pututline` (the
    /// by-`ut_id` update/append rule of `pututxline.c`); the `wtmp` append is
    /// the donor's second write.
    pub fn login<I: UtmpIo>(&mut self, io: &mut I, record: &Utmp) {
        let _ = self.legacy.pututline(io, record);
        let _ = append_utmp(io, PATH_WTMP, record);
    }

    /// `logout`: blank the matching active record, returning 1 when one was found.
    pub fn logout<I: UtmpIo>(&mut self, io: &mut I, line: &[u8]) -> i32 {
        let fd = match io.open(&self.legacy.path, true, true, false, false) {
            Ok(fd) => fd,
            Err(_) => return 0,
        };
        let mut result = 0;
        let mut offset = 0u64;
        let now = io.now();
        loop {
            let mut buffer = [0u8; UTMP_SIZE];
            let count = match io.read_at(fd, offset, &mut buffer) {
                Ok(count) => count,
                Err(_) => break,
            };
            if count != UTMP_SIZE {
                break;
            }
            let Some(mut record) = Utmp::decode(&buffer) else {
                break;
            };
            if record.ut_user[0] != 0 && cstr_eq(&record.ut_line, line) {
                record.ut_type = DEAD_PROCESS;
                record.ut_user = [0u8; UT_NAMESIZE];
                record.ut_host = [0u8; UT_HOSTSIZE];
                record.ut_tv.tv_sec = i32::try_from(now.0).unwrap_or(i32::MAX);
                record.ut_tv.tv_usec = i32::try_from(now.1).unwrap_or(0);
                let encoded = record.encode();
                if io.write_at(fd, offset, &encoded).ok() != Some(UTMP_SIZE) {
                    break;
                }
                result = 1;
            }
            offset += UTMP_SIZE as u64;
        }
        io.close(fd);
        result
    }

    /// `logwtmp`: append a line/name/host record to `_PATH_WTMP`.
    ///
    /// NetBSD's legacy `struct utmp` has no `ut_type`/`ut_pid`; the shipped
    /// `include/utmp.h` has the Linux layout, where a wtmp login is
    /// `USER_PROCESS` with the writing process id.
    pub fn logwtmp<I: UtmpIo + UtmpCaller>(
        &mut self,
        io: &mut I,
        line: &[u8],
        name: &[u8],
        host: &[u8],
    ) {
        let mut record = Utmp::with_type(USER_PROCESS);
        record.ut_pid = io.caller_pid();
        copy_field(&mut record.ut_line, line);
        copy_field(&mut record.ut_user, name);
        copy_field(&mut record.ut_host, host);
        let now = io.now();
        record.ut_tv.tv_sec = i32::try_from(now.0).unwrap_or(i32::MAX);
        record.ut_tv.tv_usec = i32::try_from(now.1).unwrap_or(0);
        let _ = append_utmp(io, PATH_WTMP, &record);
    }

    /// `updwtmp`: append `record` to `file`.
    pub fn updwtmp<I: UtmpIo>(&mut self, io: &mut I, file: &[u8], record: &Utmp) -> bool {
        append_utmp(io, file, record).is_ok()
    }

    /// `updwtmpx`: append `record` to `file` in the extended layout.
    pub fn updwtmpx<I: UtmpIo>(&mut self, io: &mut I, file: &[u8], record: &Utmpx) -> bool {
        append_utmpx(io, file, record).is_ok()
    }
}

fn append_utmp<I: UtmpIo>(io: &mut I, path: &[u8], record: &Utmp) -> Result<(), Errno> {
    let fd = io.open(path, false, true, true, true)?;
    let size = match io.size(fd) {
        Ok(size) => size,
        Err(error) => {
            io.close(fd);
            return Err(error);
        }
    };
    let encoded = record.encode();
    let written = io.write_at(fd, size, &encoded);
    if !matches!(written, Ok(count) if count == UTMP_SIZE) {
        // NetBSD logwtmp.c restores the pre-append length when the record write is short.
        let _ = io.truncate(fd, size);
    }
    let synced = io.sync(fd);
    io.close(fd);
    if written? != UTMP_SIZE {
        return Err(errno(EINVAL));
    }
    synced
}

fn append_utmpx<I: UtmpIo>(io: &mut I, path: &[u8], record: &Utmpx) -> Result<(), Errno> {
    let fd = io.open(path, false, true, true, true)?;
    let size = match io.size(fd) {
        Ok(size) => size,
        Err(error) => {
            io.close(fd);
            return Err(error);
        }
    };
    let encoded = record.encode();
    let written = io.write_at(fd, size, &encoded);
    if !matches!(written, Ok(count) if count == UTMPX_SIZE) {
        // NetBSD logwtmp.c restores the pre-append length when the record write is short.
        let _ = io.truncate(fd, size);
    }
    let synced = io.sync(fd);
    io.close(fd);
    if written? != UTMPX_SIZE {
        return Err(errno(EINVAL));
    }
    synced
}

/// `EACCES` used by a read-only stream that is asked to write.
pub const WRITE_DENIED: i32 = EACCES;
/// `ENOENT` for a missing database.
pub const NOT_FOUND: i32 = ENOENT;

#[cfg(test)]
#[path = "utmpx_ut.rs"]
mod tests;

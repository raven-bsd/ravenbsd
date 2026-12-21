// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Open flags on the filesystem wire.
//!
//! The S11 `OPEN` packet has a 16-bit `flags` field.  It does **not** carry Linux
//! `O_*` values directly: [`OpenFlags`] defines the compact wire bit set, and
//! [`OpenFlags::from_linux`] / [`OpenFlags::to_linux`] translate it for client
//! APIs and tests.
//!
//! | Bit | Wire name | Meaning |
//! |---|---|---|
//! | 0 | `WIRE_OPEN_READ` | read access (`O_RDONLY` or `O_RDWR`) |
//! | 1 | `WIRE_OPEN_WRITE` | write access (`O_WRONLY` or `O_RDWR`) |
//! | 2 | `WIRE_OPEN_CREATE` | create a missing file (`O_CREAT`) |
//! | 3 | `WIRE_OPEN_EXCL` | fail if it already exists (`O_EXCL`) |
//! | 4 | `WIRE_OPEN_TRUNC` | truncate on open (`O_TRUNC`) |
//! | 5 | `WIRE_OPEN_APPEND` | write at the end (`O_APPEND`) |
//! | 6 | `WIRE_OPEN_DIRECTORY` | require a directory (`O_DIRECTORY`) |
//! | 7 | `WIRE_OPEN_NOFOLLOW` | do not follow a final symlink (`O_NOFOLLOW`) |
//!
//! At least one of READ or WRITE is required.  EXCL requires CREATE, TRUNC and
//! APPEND require WRITE, and CREATE and TRUNC cannot be combined with DIRECTORY.
//! Unknown bits and invalid combinations are rejected with
//! [`ProtoError::InvalidOpenFlags`] (`EINVAL`).
//!
//! `O_CREAT` uses [`CREATE_FILE_MODE`] masked by [`DEFAULT_UMASK`].  Protocol
//! version 1 has no per-client umask or mode on the wire; a client that needs a
//! different mode calls `CHMOD` after the create.

use crate::ProtoError;
use crate::flags::{
    O_ACCMODE, O_APPEND, O_CREAT, O_DIRECTORY, O_EXCL, O_NOFOLLOW, O_NONBLOCK, O_RDONLY, O_RDWR,
    O_TRUNC, O_WRONLY,
};

/// Wire flag: read access.
pub const WIRE_OPEN_READ: u16 = 1 << 0;
/// Wire flag: write access.
pub const WIRE_OPEN_WRITE: u16 = 1 << 1;
/// Wire flag: create a missing file.
pub const WIRE_OPEN_CREATE: u16 = 1 << 2;
/// Wire flag: fail when the file already exists.
pub const WIRE_OPEN_EXCL: u16 = 1 << 3;
/// Wire flag: truncate the file on open.
pub const WIRE_OPEN_TRUNC: u16 = 1 << 4;
/// Wire flag: append writes at the end of the file.
pub const WIRE_OPEN_APPEND: u16 = 1 << 5;
/// Wire flag: require the path to name a directory.
pub const WIRE_OPEN_DIRECTORY: u16 = 1 << 6;
/// Wire flag: do not follow a final symbolic link.
pub const WIRE_OPEN_NOFOLLOW: u16 = 1 << 7;
/// Wire flag: non-blocking open (`O_NONBLOCK`, the G-12 wire bit).
pub const WIRE_OPEN_NONBLOCK: u16 = 1 << 8;
/// Execute-only description; never admits a public data read or write.
pub const WIRE_OPEN_EXEC: u16 = raven_abi::exec::OPEN_EXEC;

/// Mask of every wire open flag defined by protocol version 1.
pub const WIRE_OPEN_MASK: u16 = WIRE_OPEN_READ
    | WIRE_OPEN_WRITE
    | WIRE_OPEN_CREATE
    | WIRE_OPEN_EXCL
    | WIRE_OPEN_TRUNC
    | WIRE_OPEN_APPEND
    | WIRE_OPEN_DIRECTORY
    | WIRE_OPEN_NOFOLLOW
    | WIRE_OPEN_NONBLOCK
    | WIRE_OPEN_EXEC;

/// Permission bits requested for a file created by `O_CREAT`.
pub const CREATE_FILE_MODE: u32 = 0o666;
/// Server-side umask applied to [`CREATE_FILE_MODE`] in protocol version 1.
pub const DEFAULT_UMASK: u32 = 0o022;

/// Validated open flags in wire form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenFlags(u16);

impl OpenFlags {
    /// Read-only access (`O_RDONLY`).
    pub const READ: Self = Self(WIRE_OPEN_READ);
    /// Write-only access (`O_WRONLY`).
    pub const WRITE: Self = Self(WIRE_OPEN_WRITE);
    /// Read-write access (`O_RDWR`).
    pub const READ_WRITE: Self = Self(WIRE_OPEN_READ | WIRE_OPEN_WRITE);
    /// Execute-only access for a held executable.
    pub const EXEC: Self = Self(WIRE_OPEN_EXEC);

    /// Validate a raw wire value.
    pub const fn from_wire(raw: u16) -> Result<Self, ProtoError> {
        if raw & !WIRE_OPEN_MASK != 0 {
            return Err(ProtoError::InvalidOpenFlags);
        }
        if raw & WIRE_OPEN_EXEC != 0 {
            return if raw == WIRE_OPEN_EXEC {
                Ok(Self::EXEC)
            } else {
                Err(ProtoError::InvalidOpenFlags)
            };
        }
        let readable = raw & WIRE_OPEN_READ != 0;
        let writable = raw & WIRE_OPEN_WRITE != 0;
        if !readable && !writable {
            return Err(ProtoError::InvalidOpenFlags);
        }
        if raw & WIRE_OPEN_EXCL != 0 && raw & WIRE_OPEN_CREATE == 0 {
            return Err(ProtoError::InvalidOpenFlags);
        }
        if raw & (WIRE_OPEN_TRUNC | WIRE_OPEN_APPEND) != 0 && !writable {
            return Err(ProtoError::InvalidOpenFlags);
        }
        if raw & WIRE_OPEN_DIRECTORY != 0 && raw & (WIRE_OPEN_CREATE | WIRE_OPEN_TRUNC) != 0 {
            return Err(ProtoError::InvalidOpenFlags);
        }
        Ok(Self(raw))
    }

    /// Translate Linux-valued open flags into the wire representation.
    ///
    /// `flags` must contain only `O_ACCMODE`, `O_CREAT`, `O_EXCL`, `O_TRUNC`,
    /// `O_APPEND`, `O_DIRECTORY` and `O_NOFOLLOW`.  `O_RDONLY` is zero in the
    /// Linux numbering and maps to [`WIRE_OPEN_READ`].
    pub const fn from_linux(flags: u32) -> Result<Self, ProtoError> {
        let known = O_ACCMODE
            | O_CREAT
            | O_EXCL
            | O_TRUNC
            | O_APPEND
            | O_DIRECTORY
            | O_NOFOLLOW
            | O_NONBLOCK;
        if flags & !known != 0 {
            return Err(ProtoError::InvalidOpenFlags);
        }
        let mut wire = match flags & O_ACCMODE {
            O_RDONLY => WIRE_OPEN_READ,
            O_WRONLY => WIRE_OPEN_WRITE,
            O_RDWR => WIRE_OPEN_READ | WIRE_OPEN_WRITE,
            _ => return Err(ProtoError::InvalidOpenFlags),
        };
        if flags & O_CREAT != 0 {
            wire |= WIRE_OPEN_CREATE;
        }
        if flags & O_EXCL != 0 {
            wire |= WIRE_OPEN_EXCL;
        }
        if flags & O_TRUNC != 0 {
            wire |= WIRE_OPEN_TRUNC;
        }
        if flags & O_APPEND != 0 {
            wire |= WIRE_OPEN_APPEND;
        }
        if flags & O_DIRECTORY != 0 {
            wire |= WIRE_OPEN_DIRECTORY;
        }
        if flags & O_NOFOLLOW != 0 {
            wire |= WIRE_OPEN_NOFOLLOW;
        }
        if flags & O_NONBLOCK != 0 {
            wire |= WIRE_OPEN_NONBLOCK;
        }
        Self::from_wire(wire)
    }

    /// The raw wire value.
    pub const fn to_wire(self) -> u16 {
        self.0
    }

    /// Translate back to Linux-valued open flags.
    pub const fn to_linux(self) -> u32 {
        let mut flags = match (self.readable(), self.writable()) {
            (true, false) => O_RDONLY,
            (false, true) => O_WRONLY,
            _ => O_RDWR,
        };
        if self.create() {
            flags |= O_CREAT;
        }
        if self.exclusive() {
            flags |= O_EXCL;
        }
        if self.truncate() {
            flags |= O_TRUNC;
        }
        if self.append() {
            flags |= O_APPEND;
        }
        if self.directory() {
            flags |= O_DIRECTORY;
        }
        if self.nofollow() {
            flags |= O_NOFOLLOW;
        }
        if self.nonblock() {
            flags |= O_NONBLOCK;
        }
        flags
    }

    /// Whether read access was requested.
    pub const fn readable(self) -> bool {
        self.0 & WIRE_OPEN_READ != 0
    }

    /// The description admits execution without public read access.
    pub const fn executable(self) -> bool {
        self.0 & WIRE_OPEN_EXEC != 0
    }

    /// Access bits used to mint the exact provider-side native handle.
    pub const fn access_wire(self) -> u32 {
        (self.0 & (WIRE_OPEN_READ | WIRE_OPEN_WRITE | WIRE_OPEN_EXEC)) as u32
    }

    /// Whether write access was requested.
    pub const fn writable(self) -> bool {
        self.0 & WIRE_OPEN_WRITE != 0
    }

    /// Whether a missing file should be created.
    pub const fn create(self) -> bool {
        self.0 & WIRE_OPEN_CREATE != 0
    }

    /// Whether an existing file must make the open fail.
    pub const fn exclusive(self) -> bool {
        self.0 & WIRE_OPEN_EXCL != 0
    }

    /// Whether the file should be truncated on open.
    pub const fn truncate(self) -> bool {
        self.0 & WIRE_OPEN_TRUNC != 0
    }

    /// Whether writes go to the current end of the file.
    pub const fn append(self) -> bool {
        self.0 & WIRE_OPEN_APPEND != 0
    }

    /// Whether the path must name a directory.
    pub const fn directory(self) -> bool {
        self.0 & WIRE_OPEN_DIRECTORY != 0
    }

    /// Whether a final symbolic link must not be followed.
    pub const fn nofollow(self) -> bool {
        self.0 & WIRE_OPEN_NOFOLLOW != 0
    }

    /// Whether the open is non-blocking (`O_NONBLOCK`).
    pub const fn nonblock(self) -> bool {
        self.0 & WIRE_OPEN_NONBLOCK != 0
    }

    /// The mode a newly created file receives, or `None` without `O_CREAT`.
    pub const fn create_mode(self) -> Option<u32> {
        if self.create() {
            Some(CREATE_FILE_MODE & !DEFAULT_UMASK)
        } else {
            None
        }
    }
}

#[cfg(test)]
#[path = "open_ut.rs"]
mod tests;

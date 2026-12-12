// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Provider-facing `FsNode` records (scheme opcode 12).
//!
//! The broker sends one of these to a provider after a kernel-stamped `FORWARD`. Every record
//! starts with the versioned header `{version: u16 = 1, reserved: u16 = 0, reserved: u32 = 0}`
//! followed by `{kind: u16, flags: u16, input_count: u32}` and its packed fields. Byte names and
//! the nested `CallRequest` are length-prefixed in the same buffer; `input_count` is their exact
//! total. Unknown kinds, wrong versions, reserved bits, oversized names/inputs and truncation are
//! rejected. This module is transport only until R05 wires the dispatcher.

use crate::wire::{Reader, Writer};
use crate::{MAX_NAME, ProtoError};

/// Scheme opcode for a provider-facing node operation.
pub const OP_FSNODE: u16 = 12;
/// Versioned header plus the kind/flags/input-count prefix.
pub const FSNODE_HEADER_LEN: usize = 16;
/// Record version this crate speaks.
pub const FSNODE_VERSION: u16 = 1;
/// Largest captured name or request carried by one record.
pub const MAX_FSNODE_INPUT: usize = 4096;

/// `ROOT`: return the mount's directory reference.
pub const FSNODE_ROOT: u16 = 1;
/// `CHILD`: resolve one child of `dir_ref` without following a final link.
pub const FSNODE_CHILD: u16 = 2;
/// `PARENT`: return the parent of `dir_ref` after a search check.
pub const FSNODE_PARENT: u16 = 3;
/// `OPEN_FINAL`: open the final entry under a resolved parent.
pub const FSNODE_OPEN_FINAL: u16 = 4;
/// `PATH_FINAL`: perform a typed final operation under a resolved parent.
pub const FSNODE_PATH_FINAL: u16 = 5;
/// `DIR_READ`: read directory records from a provider cookie.
pub const FSNODE_DIR_READ: u16 = 6;

/// Sentinel for `expected_ref` when the final entry is expected to be missing.
pub const EXPECT_MISSING: u64 = u64::MAX;

/// `FsNodeReply.flags` bit: the reply carries one OFD attachment after the typed header.
pub const FSNODE_FLAG_OFD: u16 = 1;
/// `FsNodeReply.flags` bit: the reply carries a symlink target after the typed header.
pub const FSNODE_FLAG_LINK: u16 = 2;

/// One provider node request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsNode<'a> {
    /// `ROOT {flags}`.
    Root {
        /// Provider-defined request flags.
        flags: u16,
    },
    /// `CHILD {dir_ref, flags, name}`.
    Child {
        /// Pinned directory reference.
        dir_ref: u64,
        /// `need_link`: ask for the raw link bytes as well as the node type.
        need_link: bool,
        /// Single component name.
        name: &'a [u8],
    },
    /// `PARENT {dir_ref}`.
    Parent {
        /// Pinned directory reference.
        dir_ref: u64,
    },
    /// `OPEN_FINAL {parent, expected, wire_flags, mode, requires_dir, name}`.
    OpenFinal {
        /// Resolved parent directory reference.
        parent: u64,
        /// Expected final reference, or [`EXPECT_MISSING`].
        expected: u64,
        /// Wire open flags.
        wire_flags: u16,
        /// Creation mode.
        mode: u32,
        /// `O_DIRECTORY`/trailing-slash requirement.
        requires_dir: bool,
        /// Final component name.
        name: &'a [u8],
    },
    /// `PATH_FINAL {parent, expected, second, second_parent, name, second_name, request}`.
    PathFinal {
        /// Resolved parent directory reference of the first operand.
        parent: u64,
        /// Expected final reference of the first operand, or [`EXPECT_MISSING`].
        expected: u64,
        /// Second resolved operand: the rename destination reference (or
        /// [`EXPECT_MISSING`]), the link target inode, or [`EXPECT_MISSING`].
        second: u64,
        /// Rename destination parent reference, or `0` when there is no second name.
        second_parent: u64,
        /// Provider reference of the restricted root, or `0` when unrooted.
        root: u64,
        /// Final component name of the first operand.
        name: &'a [u8],
        /// Final component name of the rename destination; empty otherwise.
        second_name: &'a [u8],
        /// Encoded `CallRequest` for the final operation.
        request: &'a [u8],
    },
    /// `DIR_READ {dir_ref, cookie, cap}`.
    DirRead {
        /// Pinned directory reference.
        dir_ref: u64,
        /// Provider cookie from the previous read.
        cookie: u64,
        /// Maximum response bytes.
        cap: u32,
    },
}

impl<'a> FsNode<'a> {
    /// Wire kind.
    pub const fn kind(&self) -> u16 {
        match self {
            Self::Root { .. } => FSNODE_ROOT,
            Self::Child { .. } => FSNODE_CHILD,
            Self::Parent { .. } => FSNODE_PARENT,
            Self::OpenFinal { .. } => FSNODE_OPEN_FINAL,
            Self::PathFinal { .. } => FSNODE_PATH_FINAL,
            Self::DirRead { .. } => FSNODE_DIR_READ,
        }
    }

    /// Encode one record; returns its exact length.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        if out.len() < FSNODE_HEADER_LEN {
            return Err(ProtoError::Truncated);
        }
        let mut body = Writer::new(&mut out[FSNODE_HEADER_LEN..]);
        match self {
            Self::Root { flags } => {
                body.put_u16(*flags)?;
                body.put_u16(0)?;
            }
            Self::Child {
                dir_ref,
                need_link,
                name,
            } => {
                body.put_u64(*dir_ref)?;
                body.put_u16(u16::from(*need_link))?;
                body.put_u16(0)?;
                put_name(&mut body, name)?;
            }
            Self::Parent { dir_ref } => {
                body.put_u64(*dir_ref)?;
            }
            Self::OpenFinal {
                parent,
                expected,
                wire_flags,
                mode,
                requires_dir,
                name,
            } => {
                body.put_u64(*parent)?;
                body.put_u64(*expected)?;
                body.put_u16(*wire_flags)?;
                body.put_u16(u16::from(*requires_dir))?;
                body.put_u32(*mode)?;
                body.put_u32(0)?;
                put_name(&mut body, name)?;
            }
            Self::PathFinal {
                parent,
                expected,
                second,
                second_parent,
                root,
                name,
                second_name,
                request,
            } => {
                body.put_u64(*parent)?;
                body.put_u64(*expected)?;
                body.put_u64(*second)?;
                body.put_u64(*second_parent)?;
                body.put_u64(*root)?;
                put_name(&mut body, name)?;
                if *second_parent != 0 {
                    put_name(&mut body, second_name)?;
                } else if !second_name.is_empty() {
                    return Err(ProtoError::Malformed);
                }
                put_bytes(&mut body, request)?;
            }
            Self::DirRead {
                dir_ref,
                cookie,
                cap,
            } => {
                body.put_u64(*dir_ref)?;
                body.put_u64(*cookie)?;
                body.put_u32(*cap)?;
                body.put_u32(0)?;
            }
        }
        let body_len = body.position();
        let mut header = Writer::new(&mut out[..FSNODE_HEADER_LEN]);
        header.put_u16(FSNODE_VERSION)?;
        header.put_u16(0)?;
        header.put_u32(0)?;
        header.put_u16(self.kind())?;
        header.put_u16(0)?;
        header.put_u32(u32::try_from(body_len).map_err(|_| ProtoError::LengthOutOfRange)?)?;
        Ok(FSNODE_HEADER_LEN + body_len)
    }

    /// Decode one record; `input` must contain exactly one record.
    pub fn decode(input: &'a [u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(input);
        if reader.get_u16()? != FSNODE_VERSION {
            return Err(ProtoError::UnsupportedVersion);
        }
        if reader.get_u16()? != 0 || reader.get_u32()? != 0 {
            return Err(ProtoError::Malformed);
        }
        let kind = reader.get_u16()?;
        if reader.get_u16()? != 0 {
            return Err(ProtoError::Malformed);
        }
        let input_count = usize::try_from(reader.get_u32()?).map_err(|_| ProtoError::Malformed)?;
        if input_count != reader.remaining() {
            return Err(ProtoError::Malformed);
        }
        let value = match kind {
            FSNODE_ROOT => {
                let flags = reader.get_u16()?;
                if reader.get_u16()? != 0 {
                    return Err(ProtoError::Malformed);
                }
                Self::Root { flags }
            }
            FSNODE_CHILD => {
                let dir_ref = reader.get_u64()?;
                let need_link = reader.get_u16()?;
                if need_link > 1 || reader.get_u16()? != 0 {
                    return Err(ProtoError::Malformed);
                }
                Self::Child {
                    dir_ref,
                    need_link: need_link == 1,
                    name: get_name(&mut reader)?,
                }
            }
            FSNODE_PARENT => Self::Parent {
                dir_ref: reader.get_u64()?,
            },
            FSNODE_OPEN_FINAL => {
                let parent = reader.get_u64()?;
                let expected = reader.get_u64()?;
                let wire_flags = reader.get_u16()?;
                let requires_dir = reader.get_u16()?;
                if requires_dir > 1 {
                    return Err(ProtoError::Malformed);
                }
                let mode = reader.get_u32()?;
                if reader.get_u32()? != 0 {
                    return Err(ProtoError::Malformed);
                }
                Self::OpenFinal {
                    parent,
                    expected,
                    wire_flags,
                    mode,
                    requires_dir: requires_dir == 1,
                    name: get_name(&mut reader)?,
                }
            }
            FSNODE_PATH_FINAL => {
                let parent = reader.get_u64()?;
                let expected = reader.get_u64()?;
                let second = reader.get_u64()?;
                let second_parent = reader.get_u64()?;
                let root = reader.get_u64()?;
                let name = get_name(&mut reader)?;
                let second_name = if second_parent != 0 {
                    get_name(&mut reader)?
                } else {
                    &[][..]
                };
                Self::PathFinal {
                    parent,
                    expected,
                    second,
                    second_parent,
                    root,
                    name,
                    second_name,
                    request: get_bytes(&mut reader)?,
                }
            }
            FSNODE_DIR_READ => {
                let dir_ref = reader.get_u64()?;
                let cookie = reader.get_u64()?;
                let cap = reader.get_u32()?;
                if reader.get_u32()? != 0 {
                    return Err(ProtoError::Malformed);
                }
                Self::DirRead {
                    dir_ref,
                    cookie,
                    cap,
                }
            }
            other => return Err(ProtoError::UnknownOp(other)),
        };
        if !reader.is_empty() {
            return Err(ProtoError::TrailingBytes);
        }
        Ok(value)
    }
}

fn put_name(writer: &mut Writer<'_>, name: &[u8]) -> Result<(), ProtoError> {
    if !valid_component(name) {
        return Err(ProtoError::InvalidName);
    }
    put_bytes(writer, name)
}

fn get_name<'a>(reader: &mut Reader<'a>) -> Result<&'a [u8], ProtoError> {
    let name = get_bytes(reader)?;
    if !valid_component(name) {
        return Err(ProtoError::InvalidName);
    }
    Ok(name)
}

fn put_bytes(writer: &mut Writer<'_>, bytes: &[u8]) -> Result<(), ProtoError> {
    if bytes.is_empty() || bytes.len() > MAX_FSNODE_INPUT {
        return Err(ProtoError::LengthOutOfRange);
    }
    let length = u16::try_from(bytes.len()).map_err(|_| ProtoError::LengthOutOfRange)?;
    writer.put_u16(length)?;
    writer.put_bytes(bytes)?;
    Ok(())
}

fn get_bytes<'a>(reader: &mut Reader<'a>) -> Result<&'a [u8], ProtoError> {
    let length = usize::from(reader.get_u16()?);
    if length == 0 || length > MAX_FSNODE_INPUT || length > reader.remaining() {
        return Err(ProtoError::LengthOutOfRange);
    }
    Ok(reader.get_bytes(length)?)
}

/// One provider FsNode reply carried in the 64-byte inline response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FsNodeReply {
    /// Directory-entry type (`DT_*`), or zero when the node is missing.
    pub kind: u16,
    /// Provider flags (for example `1` for a present link payload).
    pub flags: u16,
    /// Provider-local node reference.
    pub reference: u64,
    /// Next directory cookie (`DIR_READ`), otherwise zero.
    pub cookie: u64,
    /// Captured link or directory-record length, otherwise zero.
    pub length: u32,
}

impl FsNodeReply {
    /// Encode into the inline reply buffer; returns the exact length.
    pub fn encode(&self, out: &mut [u8; 64]) -> Result<usize, ProtoError> {
        let mut writer = Writer::new(out);
        writer.put_u16(FSNODE_VERSION)?;
        writer.put_u16(0)?;
        writer.put_u32(0)?;
        writer.put_u16(self.kind)?;
        writer.put_u16(self.flags)?;
        writer.put_u64(self.reference)?;
        writer.put_u64(self.cookie)?;
        writer.put_u32(self.length)?;
        writer.put_u32(0)?;
        Ok(writer.position())
    }

    /// Decode one reply; `input` must contain exactly the record.
    pub fn decode(input: &[u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(input);
        if reader.get_u16()? != FSNODE_VERSION {
            return Err(ProtoError::UnsupportedVersion);
        }
        if reader.get_u16()? != 0 || reader.get_u32()? != 0 {
            return Err(ProtoError::Malformed);
        }
        let kind = reader.get_u16()?;
        let flags = reader.get_u16()?;
        let reference = reader.get_u64()?;
        let cookie = reader.get_u64()?;
        let length = reader.get_u32()?;
        if reader.get_u32()? != 0 || !reader.is_empty() {
            return Err(ProtoError::Malformed);
        }
        Ok(Self {
            kind,
            flags,
            reference,
            cookie,
            length,
        })
    }
}

/// Validate a single component name for a node record.
pub fn valid_component(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name.iter().all(|byte| *byte != b'/' && *byte != 0)
}

#[cfg(test)]
#[path = "fsnode_ut.rs"]
mod tests;

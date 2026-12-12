// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `VFS_PATH_CTL` (native selector `0x102`): typed root, byte-path and nested-request records.
//!
//! The opcode is a syscall argument; every record carries the versioned header
//! `{version: u16 = 1, reserved: u16 = 0, reserved: u32 = 0}` followed by packed LE fields.
//! Reserved bits, unknown ops, a wrong version and trailing bytes are rejected. This module is
//! the R03 transport; no producer uses it until R05 switches the namespace.

use crate::ProtoError;
use crate::wire::{Reader, Writer};

/// Native ABI selector for the path-control operation.
pub const VFS_PATH_CTL: usize = 0x102;
/// Versioned header length of every path-control record.
pub const PATH_CTL_HEADER_LEN: usize = 8;
/// Record version this crate speaks.
pub const PATH_CTL_VERSION: u16 = 1;

/// `OPEN_AT`: open `path` relative to `dir` (`Handle::NONE` means cwd; absolute ignores it).
pub const OP_OPEN_AT: u32 = 1;
/// `SET_CWD`: change the cwd to the pinned directory `dir`.
pub const OP_SET_CWD: u32 = 2;
/// `GET_CWD`: write the current absolute path into `dst` (capacity `cap`).
pub const OP_GET_CWD: u32 = 3;
/// `FORWARD`: submit the kernel-stamped nested request to a provider.
pub const OP_FORWARD: u32 = 4;
/// `REQUEST_ANCHORS`: read the request's root and base anchors.
pub const OP_REQUEST_ANCHORS: u32 = 5;
/// `MOUNT_CTL`: create, close or detach a mount control.
pub const OP_MOUNT_CTL: u32 = 6;
/// `BIND_OFD`: bind a provisional OPEN to its exact mount/provider/OFD.
pub const OP_BIND_OFD: u32 = 7;

/// One `VFS_PATH_CTL` record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathCtl {
    /// `OPEN_AT {dir, flags, mode, len, path}`.
    OpenAt {
        /// Directory anchor; `Handle::NONE` means the current cwd.
        dir: u32,
        /// Wire open flags.
        flags: u32,
        /// Creation mode for `O_CREAT`.
        mode: u32,
        /// Captured path length in bytes.
        len: u32,
        /// Captured path user address (bounded copy only).
        path: u64,
    },
    /// `SET_CWD {dir, reserved}`.
    SetCwd {
        /// Pinned directory anchor.
        dir: u32,
    },
    /// `GET_CWD {cap, reserved, dst}`.
    GetCwd {
        /// Destination capacity in bytes.
        cap: u32,
        /// Destination user address.
        dst: u64,
    },
    /// `FORWARD {parent_request, target, operation, flags, len, input, out_len, reserved, output}`.
    Forward {
        /// Parent request handle that authorizes the nested call.
        parent_request: u32,
        /// Authorized provider target handle.
        target: u32,
        /// Child operation code.
        operation: u16,
        /// Child flags.
        flags: u16,
        /// Captured input length.
        len: u32,
        /// Captured input address.
        input: u64,
        /// Output capacity.
        out_len: u32,
        /// Output address.
        output: u64,
    },
    /// `REQUEST_ANCHORS {request, reserved, out}`.
    RequestAnchors {
        /// Live request handle.
        request: u32,
        /// Output address for `{root: u32, base: u32}`.
        out: u64,
    },
    /// `MOUNT_CTL {kind, target, mount, out}`.
    MountCtl {
        /// 1 create, 2 close-if-idle, 3 detach.
        kind: u32,
        /// Scheme registration target.
        target: u32,
        /// Mount control handle, or zero for create.
        mount: u64,
        /// Output address for the boot-unique mount id.
        out: u64,
    },
    /// `BIND_OFD {active_request, mount_ctl, target_file, node_type}`.
    BindOfd {
        /// Live parent request handle.
        active_request: u32,
        /// Mount control bound to the provider.
        mount_ctl: u32,
        /// Provisional file handle.
        target_file: u32,
        /// Final node type.
        node_type: u32,
    },
}

impl PathCtl {
    /// Operation code passed separately to `VFS_PATH_CTL`.
    pub const fn op(&self) -> u32 {
        match self {
            Self::OpenAt { .. } => OP_OPEN_AT,
            Self::SetCwd { .. } => OP_SET_CWD,
            Self::GetCwd { .. } => OP_GET_CWD,
            Self::Forward { .. } => OP_FORWARD,
            Self::RequestAnchors { .. } => OP_REQUEST_ANCHORS,
            Self::MountCtl { .. } => OP_MOUNT_CTL,
            Self::BindOfd { .. } => OP_BIND_OFD,
        }
    }

    /// Encode the header and body; returns the exact record length.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        let mut writer = Writer::new(out);
        writer.put_u16(PATH_CTL_VERSION)?;
        writer.put_u16(0)?;
        writer.put_u32(0)?;
        match self {
            Self::OpenAt {
                dir,
                flags,
                mode,
                len,
                path,
            } => {
                writer.put_u32(*dir)?;
                writer.put_u32(*flags)?;
                writer.put_u32(*mode)?;
                writer.put_u32(*len)?;
                writer.put_u64(*path)?;
            }
            Self::SetCwd { dir } => {
                writer.put_u32(*dir)?;
                writer.put_u32(0)?;
            }
            Self::GetCwd { cap, dst } => {
                writer.put_u32(*cap)?;
                writer.put_u32(0)?;
                writer.put_u64(*dst)?;
            }
            Self::Forward {
                parent_request,
                target,
                operation,
                flags,
                len,
                input,
                out_len,
                output,
            } => {
                writer.put_u32(*parent_request)?;
                writer.put_u32(*target)?;
                writer.put_u16(*operation)?;
                writer.put_u16(*flags)?;
                writer.put_u32(*len)?;
                writer.put_u64(*input)?;
                writer.put_u32(*out_len)?;
                writer.put_u32(0)?;
                writer.put_u64(*output)?;
            }
            Self::RequestAnchors { request, out: dst } => {
                writer.put_u32(*request)?;
                writer.put_u32(0)?;
                writer.put_u64(*dst)?;
            }
            Self::MountCtl {
                kind,
                target,
                mount,
                out: dst,
            } => {
                writer.put_u32(*kind)?;
                writer.put_u32(*target)?;
                writer.put_u64(*mount)?;
                writer.put_u64(*dst)?;
            }
            Self::BindOfd {
                active_request,
                mount_ctl,
                target_file,
                node_type,
            } => {
                writer.put_u32(*active_request)?;
                writer.put_u32(*mount_ctl)?;
                writer.put_u32(*target_file)?;
                writer.put_u32(*node_type)?;
            }
        }
        Ok(writer.position())
    }

    /// Decode one record for `op`; `input` must be exactly one record.
    pub fn decode(op: u32, input: &[u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(input);
        let version = reader.get_u16()?;
        if version != PATH_CTL_VERSION {
            return Err(ProtoError::UnsupportedVersion);
        }
        if reader.get_u16()? != 0 || reader.get_u32()? != 0 {
            return Err(ProtoError::Malformed);
        }
        let value = match op {
            OP_OPEN_AT => Self::OpenAt {
                dir: reader.get_u32()?,
                flags: reader.get_u32()?,
                mode: reader.get_u32()?,
                len: reader.get_u32()?,
                path: reader.get_u64()?,
            },
            OP_SET_CWD => {
                let dir = reader.get_u32()?;
                if reader.get_u32()? != 0 {
                    return Err(ProtoError::Malformed);
                }
                Self::SetCwd { dir }
            }
            OP_GET_CWD => {
                let cap = reader.get_u32()?;
                if reader.get_u32()? != 0 {
                    return Err(ProtoError::Malformed);
                }
                Self::GetCwd {
                    cap,
                    dst: reader.get_u64()?,
                }
            }
            OP_FORWARD => {
                let parent_request = reader.get_u32()?;
                let target = reader.get_u32()?;
                let operation = reader.get_u16()?;
                let flags = reader.get_u16()?;
                let len = reader.get_u32()?;
                let input = reader.get_u64()?;
                let out_len = reader.get_u32()?;
                if reader.get_u32()? != 0 {
                    return Err(ProtoError::Malformed);
                }
                Self::Forward {
                    parent_request,
                    target,
                    operation,
                    flags,
                    len,
                    input,
                    out_len,
                    output: reader.get_u64()?,
                }
            }
            OP_REQUEST_ANCHORS => {
                let request = reader.get_u32()?;
                if reader.get_u32()? != 0 {
                    return Err(ProtoError::Malformed);
                }
                Self::RequestAnchors {
                    request,
                    out: reader.get_u64()?,
                }
            }
            OP_MOUNT_CTL => Self::MountCtl {
                kind: reader.get_u32()?,
                target: reader.get_u32()?,
                mount: reader.get_u64()?,
                out: reader.get_u64()?,
            },
            OP_BIND_OFD => Self::BindOfd {
                active_request: reader.get_u32()?,
                mount_ctl: reader.get_u32()?,
                target_file: reader.get_u32()?,
                node_type: reader.get_u32()?,
            },
            other => return Err(ProtoError::UnknownOp(other as u16)),
        };
        if !reader.is_empty() {
            return Err(ProtoError::TrailingBytes);
        }
        Ok(value)
    }
}

#[cfg(test)]
#[path = "path_ctl_ut.rs"]
mod tests;

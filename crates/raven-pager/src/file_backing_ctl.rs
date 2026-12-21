// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Provider-owned `FILE_BACKING_CTL` transaction model for the R06 cut.
//!
//! This is the pure half of assessment §5.1: the exact versioned records for
//! `REGISTER`, `GRANT`, `BEGIN`, `FINISH`, `READ_RESIDENT`, `PAGE_BYTES` and
//! `REVOKE_INSTANCE`, plus the provider backing/sequence/lease state machine. The kernel
//! selector and the provider relay use the same records; a second pager authority is not
//! introduced here.

use crate::index::SparseIndex;

use crate::backing::{BackingError, FileKey, LeaseState, LeaseToken};

/// Native ABI selector for `FILE_BACKING_CTL`.
pub const FILE_BACKING_CTL: u32 = 0x101;
/// Record version.
pub const CTL_VERSION: u16 = 1;
/// Versioned header size: version, reserved16, reserved32.
pub const CTL_HEADER_LEN: usize = 8;
/// `REGISTER` record size.
pub const REGISTER_LEN: usize = 16;
/// `GRANT` record size.
pub const GRANT_LEN: usize = 72;
/// `BEGIN` record size.
pub const BEGIN_LEN: usize = 64;
/// `FINISH` record size.
pub const FINISH_LEN: usize = 40;
/// `READ_RESIDENT` record size.
pub const READ_RESIDENT_LEN: usize = 64;
/// `PAGE_BYTES` record size.
pub const PAGE_BYTES_LEN: usize = 40;
/// `REVOKE_INSTANCE` record size.
pub const REVOKE_LEN: usize = 16;
/// Provider preflight for an open with write access.
pub const CHECK_WRITE_LEN: usize = 24;
/// Owner's last-unlink notification.
pub const FORGET_LEN: usize = 24;
/// The provider pins a live incarnation through FILE_RELEASE, reports the last
/// unlink, and handles retirement concurrent with ordinary reads and writes.
pub const REGISTER_INACTIVE: u32 = 2;
/// Provider accepts the versioned forward PageIn operation.
pub const REGISTER_FORWARD_FILL: u32 = 4;

/// `REGISTER`.
pub const CTL_REGISTER: u16 = 1;
/// `GRANT`.
pub const CTL_GRANT: u16 = 2;
/// `BEGIN`.
pub const CTL_BEGIN: u16 = 3;
/// `FINISH`.
pub const CTL_FINISH: u16 = 4;
/// `READ_RESIDENT`.
pub const CTL_READ_RESIDENT: u16 = 5;
/// `PAGE_BYTES`.
pub const CTL_PAGE_BYTES: u16 = 6;
/// `REVOKE_INSTANCE`.
pub const CTL_REVOKE: u16 = 7;
/// Ask whether a managed inode has live executable grants.
pub const CTL_CHECK_WRITE: u16 = 8;
/// Stop retaining the file after its last active reference.
pub const CTL_FORGET: u16 = 9;

/// Exact native record length, used to admit usercopy before allocation.
pub const fn record_len(op: u16) -> Option<usize> {
    match op {
        CTL_REGISTER => Some(REGISTER_LEN),
        CTL_GRANT => Some(GRANT_LEN),
        CTL_BEGIN => Some(BEGIN_LEN),
        CTL_FINISH => Some(FINISH_LEN),
        CTL_READ_RESIDENT => Some(READ_RESIDENT_LEN),
        CTL_PAGE_BYTES => Some(PAGE_BYTES_LEN),
        CTL_REVOKE => Some(REVOKE_LEN),
        CTL_CHECK_WRITE => Some(CHECK_WRITE_LEN),
        CTL_FORGET => Some(FORGET_LEN),
        _ => None,
    }
}

/// Private mapping.
pub const GRANT_PRIVATE: u32 = 0;
/// Shared mapping.
pub const GRANT_SHARED: u32 = 1;
/// Write transaction.
pub const BEGIN_WRITE: u32 = 1;
/// Resize transaction.
pub const BEGIN_RESIZE: u32 = 2;
/// Flush transaction.
pub const BEGIN_FLUSH: u32 = 3;
/// Bracket a permission/owner change without invalidating existing file pages.
pub const BEGIN_AUTH: u32 = 4;
/// Abort a transaction; the sequence is unchanged.
pub const FINISH_ABORT: u32 = 0;
/// Commit a transaction; the sequence advances once.
pub const FINISH_COMMIT: u32 = 1;
/// Poison the backing; no later work is admitted.
pub const FINISH_POISON: u32 = 2;

/// Why a record or backing operation was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtlError {
    /// The buffer is shorter than the operation's record.
    TooShort,
    /// The version is not [`CTL_VERSION`].
    BadVersion,
    /// The operation code is unknown.
    BadOp,
    /// A reserved field is non-zero.
    BadReserved,
    /// A field violates a protocol invariant.
    Invalid,
    /// A counter would wrap.
    Overflow,
    /// The key, grant or expected sequence is not live.
    Stale,
    /// The backing is draining; retry after the release.
    Draining,
    /// The backing was removed.
    Removed,
    /// The lease is not this backing's lease.
    WrongLease,
    /// Earlier work is still in flight.
    Busy,
    /// A reservation failed before publication.
    NoMemory,
    /// A live text reference conflicts with write access, or vice versa.
    TextBusy,
    /// An issued id has retired; its FILE_RELEASE may still be queued.
    Released,
}

impl From<BackingError> for CtlError {
    fn from(error: BackingError) -> Self {
        match error {
            BackingError::Stale => Self::Stale,
            BackingError::Draining => Self::Draining,
            BackingError::Removed => Self::Removed,
            BackingError::Busy => Self::Busy,
            BackingError::WrongLease => Self::WrongLease,
        }
    }
}

fn put_u16(out: &mut [u8], at: usize, value: u16) -> Result<(), CtlError> {
    out.get_mut(at..at + 2)
        .ok_or(CtlError::TooShort)?
        .copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn put_u32(out: &mut [u8], at: usize, value: u32) -> Result<(), CtlError> {
    out.get_mut(at..at + 4)
        .ok_or(CtlError::TooShort)?
        .copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn put_u64(out: &mut [u8], at: usize, value: u64) -> Result<(), CtlError> {
    out.get_mut(at..at + 8)
        .ok_or(CtlError::TooShort)?
        .copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn get_u16(input: &[u8], at: usize) -> Result<u16, CtlError> {
    Ok(u16::from_le_bytes(
        input
            .get(at..at + 2)
            .ok_or(CtlError::TooShort)?
            .try_into()
            .map_err(|_| CtlError::TooShort)?,
    ))
}

fn get_u32(input: &[u8], at: usize) -> Result<u32, CtlError> {
    Ok(u32::from_le_bytes(
        input
            .get(at..at + 4)
            .ok_or(CtlError::TooShort)?
            .try_into()
            .map_err(|_| CtlError::TooShort)?,
    ))
}

fn get_u64(input: &[u8], at: usize) -> Result<u64, CtlError> {
    Ok(u64::from_le_bytes(
        input
            .get(at..at + 8)
            .ok_or(CtlError::TooShort)?
            .try_into()
            .map_err(|_| CtlError::TooShort)?,
    ))
}

/// One exact `FILE_BACKING_CTL` record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtlRecord {
    /// Register a provider instance and return an owner-only `ProviderCtl`.
    Register {
        /// Provider scheme-server handle.
        scheme_server: u32,
        /// Bit 0 is read-only, bit 1 opts into inactive leases.
        flags: u32,
    },
    /// Grant one file range into the managed lane.
    Grant {
        /// Owner-only provider control.
        ctl: u32,
        /// [`GRANT_PRIVATE`] or [`GRANT_SHARED`].
        mode: u32,
        /// Provider inode.
        ino: u64,
        /// Nonzero incarnation.
        incarnation: u64,
        /// Current published size.
        size: u64,
        /// Grant offset.
        offset: u64,
        /// Grant length.
        len: u64,
        /// Permitted protection ceiling.
        max_prot: u32,
        /// Reserved zero.
        reserved: u32,
        /// User address receiving `{backing_id, seq, lease}`.
        lease_out: u64,
    },
    /// Begin a write, resize or flush transaction.
    Begin {
        /// Owner-only provider control.
        ctl: u32,
        /// 1 write, 2 resize, 3 flush.
        kind: u32,
        /// Live backing id.
        backing: u64,
        /// Expected published sequence.
        expected_seq: u64,
        /// First byte of the candidate range.
        first: u64,
        /// End byte of the candidate range.
        end: u64,
        /// Candidate input address.
        in_ptr: u64,
        /// Candidate input length.
        in_len: u64,
    },
    /// Finish a prepared transaction exactly once.
    Finish {
        /// Owner-only provider control.
        ctl: u32,
        /// 0 abort, 1 commit, 2 poison.
        outcome: u32,
        /// Exact transaction token.
        token: u64,
        /// Published size on resize/commit.
        size: u64,
        /// Committed write prefix count.
        count: u64,
    },
    /// Copy a resident prefix or flush a frozen dirty page.
    ReadResident {
        /// Owner-only provider control.
        ctl: u32,
        /// Mode 0 reading by backing, mode 1 flush cursor.
        mode: u32,
        /// Backing id or flush token.
        id: u64,
        /// Published sequence.
        seq: u64,
        /// Range offset.
        offset: u64,
        /// Range length.
        len: u64,
        /// User destination.
        dst: u64,
        /// User address receiving the next resident boundary.
        next_out: u64,
    },
    /// Supply or copy the authenticated request's page body.
    /// A forward PageIn can supply a contiguous prefix starting at demand.
    PageBytes {
        /// Authenticated page request.
        request: u32,
        /// Reserved zero.
        reserved: u32,
        /// Exact page token.
        token: u64,
        /// User data address.
        data_ptr: u64,
        /// Exact body length, ending at a page boundary or the backing's EOF.
        len: u64,
    },
    /// Check a provider-local backing before granting an ordinary writer.
    CheckWrite {
        /// Owner-only provider control.
        ctl: u32,
        /// Monotonic provider-local backing id.
        backing: u64,
    },
    /// Disallow future inactive residency without affecting live access.
    Forget {
        /// Owner-only provider control.
        ctl: u32,
        /// Monotonic provider-local backing id.
        backing: u64,
    },
    /// Revoke a provider instance terminally.
    Revoke {
        /// Owner-only provider control.
        ctl: u32,
        /// Terminal errno.
        errno: u32,
    },
}

impl CtlRecord {
    /// The operation code.
    pub const fn op(&self) -> u16 {
        match self {
            Self::Register { .. } => CTL_REGISTER,
            Self::Grant { .. } => CTL_GRANT,
            Self::Begin { .. } => CTL_BEGIN,
            Self::Finish { .. } => CTL_FINISH,
            Self::ReadResident { .. } => CTL_READ_RESIDENT,
            Self::PageBytes { .. } => CTL_PAGE_BYTES,
            Self::Revoke { .. } => CTL_REVOKE,
            Self::CheckWrite { .. } => CTL_CHECK_WRITE,
            Self::Forget { .. } => CTL_FORGET,
        }
    }

    fn header(&self, out: &mut [u8], op: u16) -> Result<(), CtlError> {
        put_u16(out, 0, CTL_VERSION)?;
        put_u16(out, 2, op)?;
        put_u32(out, 4, 0)
    }

    /// Encode the exact record; returns the number of bytes written.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, CtlError> {
        match *self {
            Self::Register {
                scheme_server,
                flags,
            } => {
                if out.len() < REGISTER_LEN {
                    return Err(CtlError::TooShort);
                }
                self.header(out, CTL_REGISTER)?;
                put_u32(out, 8, scheme_server)?;
                put_u32(out, 12, flags)?;
                Ok(REGISTER_LEN)
            }
            Self::Grant {
                ctl,
                mode,
                ino,
                incarnation,
                size,
                offset,
                len,
                max_prot,
                reserved,
                lease_out,
            } => {
                if out.len() < GRANT_LEN {
                    return Err(CtlError::TooShort);
                }
                if mode != GRANT_PRIVATE && mode != GRANT_SHARED {
                    return Err(CtlError::Invalid);
                }
                if reserved != 0 || incarnation == 0 || lease_out == 0 {
                    return Err(CtlError::BadReserved);
                }
                offset.checked_add(len).ok_or(CtlError::Invalid)?;
                self.header(out, CTL_GRANT)?;
                put_u32(out, 8, ctl)?;
                put_u32(out, 12, mode)?;
                put_u64(out, 16, ino)?;
                put_u64(out, 24, incarnation)?;
                put_u64(out, 32, size)?;
                put_u64(out, 40, offset)?;
                put_u64(out, 48, len)?;
                put_u32(out, 56, max_prot)?;
                put_u32(out, 60, reserved)?;
                put_u64(out, 64, lease_out)?;
                Ok(GRANT_LEN)
            }
            Self::Begin {
                ctl,
                kind,
                backing,
                expected_seq,
                first,
                end,
                in_ptr,
                in_len,
            } => {
                if out.len() < BEGIN_LEN {
                    return Err(CtlError::TooShort);
                }
                if !matches!(kind, BEGIN_WRITE | BEGIN_RESIZE | BEGIN_FLUSH | BEGIN_AUTH)
                    || backing == 0
                    || first > end
                {
                    return Err(CtlError::Invalid);
                }
                if kind != BEGIN_WRITE && in_len != 0 {
                    return Err(CtlError::Invalid);
                }
                self.header(out, CTL_BEGIN)?;
                put_u32(out, 8, ctl)?;
                put_u32(out, 12, kind)?;
                put_u64(out, 16, backing)?;
                put_u64(out, 24, expected_seq)?;
                put_u64(out, 32, first)?;
                put_u64(out, 40, end)?;
                put_u64(out, 48, in_ptr)?;
                put_u64(out, 56, in_len)?;
                Ok(BEGIN_LEN)
            }
            Self::Finish {
                ctl,
                outcome,
                token,
                size,
                count,
            } => {
                if out.len() < FINISH_LEN {
                    return Err(CtlError::TooShort);
                }
                if outcome > FINISH_POISON || token == 0 {
                    return Err(CtlError::Invalid);
                }
                if outcome != FINISH_COMMIT && (size != 0 || count != 0) {
                    return Err(CtlError::Invalid);
                }
                self.header(out, CTL_FINISH)?;
                put_u32(out, 8, ctl)?;
                put_u32(out, 12, outcome)?;
                put_u64(out, 16, token)?;
                put_u64(out, 24, size)?;
                put_u64(out, 32, count)?;
                Ok(FINISH_LEN)
            }
            Self::ReadResident {
                ctl,
                mode,
                id,
                seq,
                offset,
                len,
                dst,
                next_out,
            } => {
                if out.len() < READ_RESIDENT_LEN {
                    return Err(CtlError::TooShort);
                }
                if mode > 1 || id == 0 || next_out == 0 {
                    return Err(CtlError::Invalid);
                }
                offset.checked_add(len).ok_or(CtlError::Invalid)?;
                self.header(out, CTL_READ_RESIDENT)?;
                put_u32(out, 8, ctl)?;
                put_u32(out, 12, mode)?;
                put_u64(out, 16, id)?;
                put_u64(out, 24, seq)?;
                put_u64(out, 32, offset)?;
                put_u64(out, 40, len)?;
                put_u64(out, 48, dst)?;
                put_u64(out, 56, next_out)?;
                Ok(READ_RESIDENT_LEN)
            }
            Self::PageBytes {
                request,
                reserved,
                token,
                data_ptr,
                len,
            } => {
                if out.len() < PAGE_BYTES_LEN {
                    return Err(CtlError::TooShort);
                }
                if reserved != 0 || token == 0 || len == 0 {
                    return Err(CtlError::Invalid);
                }
                self.header(out, CTL_PAGE_BYTES)?;
                put_u32(out, 8, request)?;
                put_u32(out, 12, reserved)?;
                put_u64(out, 16, token)?;
                put_u64(out, 24, data_ptr)?;
                put_u64(out, 32, len)?;
                Ok(PAGE_BYTES_LEN)
            }
            Self::CheckWrite { ctl, backing } | Self::Forget { ctl, backing } => {
                if out.len() < CHECK_WRITE_LEN {
                    return Err(CtlError::TooShort);
                }
                if backing == 0 {
                    return Err(CtlError::Invalid);
                }
                self.header(out, self.op())?;
                put_u32(out, 8, ctl)?;
                put_u32(out, 12, 0)?;
                put_u64(out, 16, backing)?;
                Ok(CHECK_WRITE_LEN)
            }
            Self::Revoke { ctl, errno } => {
                if out.len() < REVOKE_LEN {
                    return Err(CtlError::TooShort);
                }
                self.header(out, CTL_REVOKE)?;
                put_u32(out, 8, ctl)?;
                put_u32(out, 12, errno)?;
                Ok(REVOKE_LEN)
            }
        }
    }

    /// Decode one exact record.
    pub fn decode(input: &[u8]) -> Result<Self, CtlError> {
        if input.len() < CTL_HEADER_LEN {
            return Err(CtlError::TooShort);
        }
        if get_u16(input, 0)? != CTL_VERSION {
            return Err(CtlError::BadVersion);
        }
        if get_u32(input, 4)? != 0 {
            return Err(CtlError::BadReserved);
        }
        let op = get_u16(input, 2)?;
        let size = record_len(op).ok_or(CtlError::BadOp)?;
        if input.len() < size {
            return Err(CtlError::TooShort);
        }
        if input.len() > size {
            return Err(CtlError::Invalid);
        }
        match op {
            CTL_REGISTER => Ok(Self::Register {
                scheme_server: get_u32(input, 8)?,
                flags: get_u32(input, 12)?,
            }),
            CTL_GRANT => {
                let mode = get_u32(input, 12)?;
                if mode != GRANT_PRIVATE && mode != GRANT_SHARED {
                    return Err(CtlError::Invalid);
                }
                let incarnation = get_u64(input, 24)?;
                let offset = get_u64(input, 40)?;
                let len = get_u64(input, 48)?;
                let reserved = get_u32(input, 60)?;
                let lease_out = get_u64(input, 64)?;
                if incarnation == 0
                    || lease_out == 0
                    || reserved != 0
                    || offset.checked_add(len).is_none()
                {
                    return Err(CtlError::Invalid);
                }
                Ok(Self::Grant {
                    ctl: get_u32(input, 8)?,
                    mode,
                    ino: get_u64(input, 16)?,
                    incarnation,
                    size: get_u64(input, 32)?,
                    offset,
                    len,
                    max_prot: get_u32(input, 56)?,
                    reserved,
                    lease_out,
                })
            }
            CTL_BEGIN => {
                let kind = get_u32(input, 12)?;
                let backing = get_u64(input, 16)?;
                let first = get_u64(input, 32)?;
                let end = get_u64(input, 40)?;
                let in_len = get_u64(input, 56)?;
                if !matches!(kind, BEGIN_WRITE | BEGIN_RESIZE | BEGIN_FLUSH | BEGIN_AUTH)
                    || backing == 0
                    || first > end
                    || (kind != BEGIN_WRITE && in_len != 0)
                {
                    return Err(CtlError::Invalid);
                }
                Ok(Self::Begin {
                    ctl: get_u32(input, 8)?,
                    kind,
                    backing,
                    expected_seq: get_u64(input, 24)?,
                    first,
                    end,
                    in_ptr: get_u64(input, 48)?,
                    in_len,
                })
            }
            CTL_FINISH => {
                let outcome = get_u32(input, 12)?;
                let token = get_u64(input, 16)?;
                let size = get_u64(input, 24)?;
                let count = get_u64(input, 32)?;
                if outcome > FINISH_POISON
                    || token == 0
                    || (outcome != FINISH_COMMIT && (size != 0 || count != 0))
                {
                    return Err(CtlError::Invalid);
                }
                Ok(Self::Finish {
                    ctl: get_u32(input, 8)?,
                    outcome,
                    token,
                    size,
                    count,
                })
            }
            CTL_READ_RESIDENT => {
                let mode = get_u32(input, 12)?;
                let id = get_u64(input, 16)?;
                let offset = get_u64(input, 32)?;
                let len = get_u64(input, 40)?;
                let next_out = get_u64(input, 56)?;
                if mode > 1 || id == 0 || next_out == 0 || offset.checked_add(len).is_none() {
                    return Err(CtlError::Invalid);
                }
                Ok(Self::ReadResident {
                    ctl: get_u32(input, 8)?,
                    mode,
                    id,
                    seq: get_u64(input, 24)?,
                    offset,
                    len,
                    dst: get_u64(input, 48)?,
                    next_out,
                })
            }
            CTL_PAGE_BYTES => {
                let reserved = get_u32(input, 12)?;
                let token = get_u64(input, 16)?;
                let len = get_u64(input, 32)?;
                if reserved != 0 || token == 0 || len == 0 {
                    return Err(CtlError::Invalid);
                }
                Ok(Self::PageBytes {
                    request: get_u32(input, 8)?,
                    reserved,
                    token,
                    data_ptr: get_u64(input, 24)?,
                    len,
                })
            }
            CTL_CHECK_WRITE | CTL_FORGET => {
                if get_u32(input, 12)? != 0 {
                    return Err(CtlError::BadReserved);
                }
                let backing = get_u64(input, 16)?;
                if backing == 0 {
                    return Err(CtlError::Invalid);
                }
                let ctl = get_u32(input, 8)?;
                Ok(if op == CTL_FORGET {
                    Self::Forget { ctl, backing }
                } else {
                    Self::CheckWrite { ctl, backing }
                })
            }
            CTL_REVOKE => Ok(Self::Revoke {
                ctl: get_u32(input, 8)?,
                errno: get_u32(input, 12)?,
            }),
            _ => Err(CtlError::BadOp),
        }
    }
}

/// Access held by a grant until the last handle or mapping drops it. Private
/// stores are COW and never make the underlying file a writer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantAccess {
    /// Ordinary immutable source.
    Read,
    /// A private executable map holds the source stable.
    Text,
    /// A shared map may write the backing even after descriptor close.
    Writer,
}

/// One granted backing and its lease/sequence state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackingEntry {
    /// Live file identity.
    pub key: FileKey,
    /// Published size.
    pub size: u64,
    /// Published content sequence.
    pub seq: u64,
    /// Permission and ownership generation (independent of file contents).
    pub auth_seq: u64,
    /// Metadata is being changed by the provider.
    pub auth_pending: bool,
    /// Exact lease token.
    pub lease: LeaseToken,
    /// Lease lifecycle.
    pub state: LeaseState,
    /// Admitted page/transaction work.
    pub in_flight: u32,
    /// Mapping mode.
    pub mode: u32,
    /// Granted `[offset, end)`.
    pub offset: u64,
    /// Granted length.
    pub length: u64,
    /// Permitted protection ceiling.
    pub max_prot: u32,
    /// Terminal poison flag.
    pub poisoned: bool,
    text: u32,
    writers: u32,
}

/// One live in-flight transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transaction {
    /// Backing id.
    pub backing: u64,
    /// Expected sequence.
    pub seq: u64,
    /// Transaction kind.
    pub kind: u32,
    /// Candidate range.
    pub first: u64,
    /// Candidate end.
    pub end: u64,
    /// Candidate input length.
    pub in_len: u64,
}

/// The provider-owned backing transaction table.
pub struct BackingCtl {
    provider: u64,
    next_backing: u64,
    next_seq: u64,
    next_lease: u64,
    next_token: u64,
    by_key: SparseIndex<FileKey, u64>,
    entries: SparseIndex<u64, BackingEntry>,
    tokens: SparseIndex<u64, Transaction>,
    revoked: bool,
}

impl BackingCtl {
    /// Create a provider table; zero is reserved.
    pub fn new(provider: u64) -> Option<Self> {
        if provider == 0 {
            return None;
        }
        Some(Self {
            provider,
            next_backing: 1,
            next_seq: 1,
            next_lease: 1,
            next_token: 1,
            by_key: SparseIndex::new(),
            entries: SparseIndex::new(),
            tokens: SparseIndex::new(),
            revoked: false,
        })
    }

    /// The provider identity.
    pub const fn provider(&self) -> u64 {
        self.provider
    }

    /// IDs are monotonic within this registration. A retired id can be
    /// distinguished from an unknown id without an unbounded tombstone map.
    pub fn lookup(&self, id: u64) -> Result<BackingEntry, CtlError> {
        if self.revoked {
            return Err(CtlError::Removed);
        }
        self.entry(id)
            .ok_or(if (1..self.next_backing).contains(&id) {
                CtlError::Released
            } else {
                CtlError::Stale
            })
    }

    /// Validate both admission and staging, including a delayed reply that
    /// crossed a commit of exactly the same length.
    pub fn validate_page(
        &self,
        id: u64,
        key: FileKey,
        lease: LeaseToken,
        seq: u64,
        size: u64,
    ) -> Result<(), CtlError> {
        let entry = self.lookup(id)?;
        if entry.key != key
            || entry.lease != lease
            || entry.seq != seq
            || entry.size != size
            || entry.poisoned
            || entry.state != LeaseState::Routable
        {
            return Err(CtlError::Stale);
        }
        if entry.in_flight != 0 {
            return Err(CtlError::Busy);
        }
        Ok(())
    }

    /// Grant a live file range; a repeat of the same key returns the same backing/seq/lease.
    pub fn grant(
        &mut self,
        key: FileKey,
        mode: u32,
        size: u64,
        offset: u64,
        length: u64,
        max_prot: u32,
    ) -> Result<(u64, u64, LeaseToken), CtlError> {
        if self.revoked {
            return Err(CtlError::Removed);
        }
        if key.provider.get() != self.provider
            || key.incarnation == 0
            || !matches!(mode, GRANT_PRIVATE | GRANT_SHARED)
            || length == 0
            || offset.checked_add(length).is_none()
        {
            return Err(CtlError::Invalid);
        }
        if let Some(backing) = self.by_key.get(&key).copied() {
            let entry = self.entries.get(&backing).ok_or(CtlError::Stale)?;
            if entry.state == LeaseState::Removed || entry.poisoned {
                return Err(CtlError::Stale);
            }
            if entry.size != size {
                return Err(CtlError::Stale);
            }
            if entry.state == LeaseState::Closing {
                return Err(CtlError::Draining);
            }
            return Ok((backing, entry.seq, entry.lease));
        }
        self.entries
            .reserve_entry()
            .map_err(|_| CtlError::NoMemory)?;
        self.by_key
            .reserve_entry()
            .map_err(|_| CtlError::NoMemory)?;
        let backing = self.next_backing;
        self.next_backing = backing.checked_add(1).ok_or(CtlError::Overflow)?;
        let seq = self.next_seq;
        self.next_seq = seq.checked_add(1).ok_or(CtlError::Overflow)?;
        let lease = LeaseToken::new(self.next_lease).ok_or(CtlError::Overflow)?;
        self.next_lease = self.next_lease.checked_add(1).ok_or(CtlError::Overflow)?;
        self.entries.insert_reserved(
            backing,
            BackingEntry {
                key,
                size,
                seq,
                auth_seq: 1,
                auth_pending: false,
                lease,
                state: LeaseState::Routable,
                in_flight: 0,
                mode,
                offset,
                length,
                max_prot,
                poisoned: false,
                text: 0,
                writers: 0,
            },
        );
        self.by_key.insert_reserved(key, backing);
        Ok((backing, seq, lease))
    }

    /// NetBSD vfs_vnops.c vn_marktext / vn_writechk exclusion, serialized
    /// with mutation admission. Count grant objects, never mapping fragments.
    pub fn hold(&mut self, backing: u64, seq: u64, access: GrantAccess) -> Result<(), CtlError> {
        let entry = self.entries.get_mut(&backing).ok_or(CtlError::Stale)?;
        if entry.state != LeaseState::Routable || entry.poisoned || entry.seq != seq {
            return Err(CtlError::Stale);
        }
        let count = match access {
            GrantAccess::Read => return Ok(()),
            GrantAccess::Text if entry.writers != 0 || entry.in_flight != 0 => {
                return Err(CtlError::TextBusy);
            }
            GrantAccess::Writer if entry.text != 0 => return Err(CtlError::TextBusy),
            GrantAccess::Text => &mut entry.text,
            GrantAccess::Writer => &mut entry.writers,
        };
        *count = count.checked_add(1).ok_or(CtlError::Overflow)?;
        Ok(())
    }

    /// Release one previously acquired reference, including failed delivery.
    pub fn unhold(&mut self, backing: u64, access: GrantAccess) {
        let Some(entry) = self.entries.get_mut(&backing) else {
            return;
        };
        let count = match access {
            GrantAccess::Read => return,
            GrantAccess::Text => &mut entry.text,
            GrantAccess::Writer => &mut entry.writers,
        };
        debug_assert_ne!(*count, 0);
        *count = count.saturating_sub(1);
    }

    /// A final release may have retired this id before the provider received
    /// FILE_RELEASE. Backing ids never repeat within a provider.
    pub fn check_write(&self, backing: u64) -> Result<(), CtlError> {
        if self.revoked {
            return Err(CtlError::Removed);
        }
        if self
            .entries
            .get(&backing)
            .is_some_and(|entry| entry.text != 0)
        {
            return Err(CtlError::TextBusy);
        }
        Ok(())
    }

    /// Admit one page/transaction against the exact backing and sequence.
    pub fn begin(
        &mut self,
        backing: u64,
        kind: u32,
        expected_seq: u64,
        first: u64,
        end: u64,
        in_len: u64,
    ) -> Result<u64, CtlError> {
        if self.revoked {
            return Err(CtlError::Removed);
        }
        let entry = self.entries.get_mut(&backing).ok_or(CtlError::Stale)?;
        match entry.state {
            LeaseState::Removed => return Err(CtlError::Removed),
            LeaseState::Closing => return Err(CtlError::Draining),
            LeaseState::Routable => {}
        }
        if entry.poisoned || entry.seq != expected_seq {
            return Err(CtlError::Stale);
        }
        if !matches!(kind, BEGIN_WRITE | BEGIN_RESIZE | BEGIN_FLUSH | BEGIN_AUTH)
            || first > end
            || (kind != BEGIN_WRITE && in_len != 0)
            || (kind == BEGIN_WRITE && in_len != end.saturating_sub(first))
        {
            return Err(CtlError::Invalid);
        }
        // A provider must not commit two storage changes against one
        // sequence and discover the conflict only at the second FINISH.
        if entry.in_flight != 0 || entry.auth_pending {
            return Err(CtlError::Busy);
        }
        if entry.text != 0 && matches!(kind, BEGIN_WRITE | BEGIN_RESIZE) {
            return Err(CtlError::TextBusy);
        }
        // A provider must never commit a change which cannot be published.
        let next = if kind == BEGIN_AUTH {
            entry.auth_seq
        } else {
            entry.seq
        }
        .checked_add(1)
        .ok_or(CtlError::Overflow)?;
        self.tokens
            .reserve_entry()
            .map_err(|_| CtlError::NoMemory)?;
        let token = self.next_token;
        self.next_token = token.checked_add(1).ok_or(CtlError::Overflow)?;
        self.tokens.insert_reserved(
            token,
            Transaction {
                backing,
                seq: expected_seq,
                kind,
                first,
                end,
                in_len,
            },
        );
        if kind == BEGIN_AUTH {
            entry.auth_seq = next;
            entry.auth_pending = true;
        } else {
            entry.in_flight = entry.in_flight.saturating_add(1);
        }
        Ok(token)
    }

    /// Finish a prepared transaction exactly once; returns the published sequence.
    pub fn finish(
        &mut self,
        token: u64,
        outcome: u32,
        size: u64,
        count: u64,
    ) -> Result<u64, CtlError> {
        let transaction = self.tokens.remove(&token).ok_or(CtlError::Stale)?;
        let entry = self
            .entries
            .get_mut(&transaction.backing)
            .ok_or(CtlError::Stale)?;
        if transaction.kind == BEGIN_AUTH {
            entry.auth_pending = false;
            return Ok(entry.seq);
        }
        entry.in_flight = entry.in_flight.saturating_sub(1);
        if entry.state == LeaseState::Removed {
            return Err(CtlError::Removed);
        }
        if entry.seq != transaction.seq || entry.poisoned {
            return Err(CtlError::Stale);
        }
        match outcome {
            FINISH_ABORT => Ok(entry.seq),
            FINISH_POISON => {
                entry.poisoned = true;
                Ok(entry.seq)
            }
            FINISH_COMMIT => {
                if transaction.kind == BEGIN_WRITE && count > transaction.in_len {
                    return Err(CtlError::Invalid);
                }
                let next = entry.seq.checked_add(1).ok_or(CtlError::Overflow)?;
                entry.seq = next;
                if matches!(transaction.kind, BEGIN_RESIZE | BEGIN_WRITE) {
                    entry.size = size;
                }
                Ok(next)
            }
            _ => Err(CtlError::Invalid),
        }
    }

    /// Start draining a backing; new grants return `Draining`.
    pub fn close(&mut self, backing: u64) -> Result<(), CtlError> {
        let entry = self.entries.get_mut(&backing).ok_or(CtlError::Stale)?;
        match entry.state {
            LeaseState::Removed => Err(CtlError::Removed),
            LeaseState::Closing => Ok(()),
            LeaseState::Routable => {
                entry.state = LeaseState::Closing;
                Ok(())
            }
        }
    }

    /// Release the exact lease after earlier work retired.
    pub fn release(&mut self, backing: u64, lease: LeaseToken) -> Result<(), CtlError> {
        let entry = self.entries.get_mut(&backing).ok_or(CtlError::Stale)?;
        if entry.lease != lease {
            return Err(CtlError::WrongLease);
        }
        match entry.state {
            LeaseState::Removed => Err(CtlError::Removed),
            LeaseState::Routable => Err(CtlError::Busy),
            LeaseState::Closing
                if entry.in_flight != 0
                    || entry.auth_pending
                    || entry.text != 0
                    || entry.writers != 0 =>
            {
                Err(CtlError::Busy)
            }
            LeaseState::Closing => {
                let key = entry.key;
                self.by_key.remove(&key);
                self.entries.remove(&backing);
                Ok(())
            }
        }
    }

    /// Revoke the instance terminally; every backing is removed.
    pub fn revoke(&mut self) {
        self.revoked = true;
        self.entries.clear();
        self.by_key.clear();
        self.tokens.clear();
    }

    /// The live entry for a backing id.
    pub fn entry(&self, backing: u64) -> Option<BackingEntry> {
        self.entries.get(&backing).copied()
    }

    /// Number of live backing entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when the provider has no backing entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
#[path = "file_backing_ctl_ut.rs"]
mod tests;

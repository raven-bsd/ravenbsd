// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Provider-side `FILE_BACKING_CTL` wrappers for the R06 managed file cut.
//!
//! The provider registers its scheme instance, grants exact file ranges, and stages page bodies
//! through `PAGE_BYTES`. The kernel selector is `0x101` in the reserved pager range; the records
//! are the exact versioned `raven_pager::file_backing_ctl` layout shared with the kernel.

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_pager::file_backing_ctl::{
    BEGIN_AUTH, BEGIN_FLUSH, BEGIN_RESIZE, BEGIN_WRITE, CTL_BEGIN, CTL_FINISH, CTL_GRANT,
    CTL_PAGE_BYTES, CTL_READ_RESIDENT, CTL_REGISTER, CTL_REVOKE, CtlRecord, FINISH_ABORT,
    FINISH_COMMIT, FINISH_POISON, GRANT_PRIVATE, GRANT_SHARED,
};

use crate::sys;

/// Native `FILE_BACKING_CTL` selector.
pub const FILE_BACKING_CTL: usize = 0x101;

/// Exact `{backing_id, seq, lease}` written by `GRANT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseTuple {
    /// Live backing id.
    pub backing: u64,
    /// Published content sequence.
    pub seq: u64,
    /// Exact lease token.
    pub lease: u64,
}

fn checked(value: isize) -> Result<usize, Errno> {
    Errno::from_ret(value)
}

fn send(record: &CtlRecord) -> Result<usize, Errno> {
    let mut bytes = [0u8; 72];
    let length = record.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
    checked(sys::syscall6(
        FILE_BACKING_CTL,
        record.op() as usize,
        bytes.as_ptr() as usize,
        length,
        0,
        0,
        0,
    ))
}

/// Register one provider instance and return its owner-only control handle.
pub fn register(scheme_server: Handle, read_only: bool) -> Result<Handle, Errno> {
    register_flags(scheme_server, u32::from(read_only))
}

/// Register with reclaimable file leases. The provider must pin each backing
/// through FILE_RELEASE, call `forget` on last unlink and handle ENOENT on
/// BEGIN / READ_RESIDENT when retirement wins the race with a provider call.
pub fn register_inactive(scheme_server: Handle, read_only: bool) -> Result<Handle, Errno> {
    register_flags(
        scheme_server,
        u32::from(read_only) | raven_pager::file_backing_ctl::REGISTER_INACTIVE,
    )
}

/// Register with inactive leases and bounded forward PageIn support.
pub fn register_forward_fill(scheme_server: Handle, read_only: bool) -> Result<Handle, Errno> {
    register_flags(
        scheme_server,
        u32::from(read_only)
            | raven_pager::file_backing_ctl::REGISTER_INACTIVE
            | raven_pager::file_backing_ctl::REGISTER_FORWARD_FILL,
    )
}

fn register_flags(scheme_server: Handle, flags: u32) -> Result<Handle, Errno> {
    let value = send(&CtlRecord::Register {
        scheme_server: scheme_server.0,
        flags,
    })?;
    u32::try_from(value).map(Handle).map_err(|_| Errno::EINVAL)
}

/// Grant one exact range on a live file and return the transferable grant handle.
#[allow(clippy::too_many_arguments)]
pub fn grant(
    ctl: Handle,
    shared: bool,
    ino: u64,
    incarnation: u64,
    size: u64,
    offset: u64,
    len: u64,
    max_prot: u32,
) -> Result<(Handle, LeaseTuple), Errno> {
    let mut output = [0u64; 3];
    let mode = if shared { GRANT_SHARED } else { GRANT_PRIVATE };
    let value = send(&CtlRecord::Grant {
        ctl: ctl.0,
        mode,
        ino,
        incarnation,
        size,
        offset,
        len,
        max_prot,
        reserved: 0,
        lease_out: output.as_mut_ptr() as usize as u64,
    })?;
    let handle = u32::try_from(value)
        .map(Handle)
        .map_err(|_| Errno::EINVAL)?;
    Ok((
        handle,
        LeaseTuple {
            backing: output[0],
            seq: output[1],
            lease: output[2],
        },
    ))
}

/// Check the backing before admitting a writer in the provider's serialized
/// open path. The provider also excludes existing writable OFDs at text grant.
pub fn check_write(ctl: Handle, backing: u64) -> Result<(), Errno> {
    send(&CtlRecord::CheckWrite {
        ctl: ctl.0,
        backing,
    })
    .map(|_| ())
}

/// Expire an inactive lease or mark a live one for final release.
pub fn forget(ctl: Handle, backing: u64) -> Result<(), Errno> {
    send(&CtlRecord::Forget {
        ctl: ctl.0,
        backing,
    })
    .map(|_| ())
}

/// Undo a grant the provider could not attach to its reply.
pub fn close_grant(grant: Handle) -> Result<(), Errno> {
    sys::handle_close(grant)
}

/// Begin one write/resize/flush transaction and return its token.
#[allow(clippy::too_many_arguments)]
pub fn begin(
    ctl: Handle,
    kind: u32,
    backing: u64,
    expected_seq: u64,
    first: u64,
    end: u64,
    input: &[u8],
) -> Result<u64, Errno> {
    if !matches!(kind, BEGIN_WRITE | BEGIN_RESIZE | BEGIN_FLUSH | BEGIN_AUTH) {
        return Err(Errno::EINVAL);
    }
    let value = send(&CtlRecord::Begin {
        ctl: ctl.0,
        kind,
        backing,
        expected_seq,
        first,
        end,
        in_ptr: input.as_ptr() as usize as u64,
        in_len: input.len() as u64,
    })?;
    u64::try_from(value).map_err(|_| Errno::EINVAL)
}

/// Publish a metadata change to exec's authorization generation before
/// changing mode or owner. Existing mappings keep their content sequence.
/// The provider serializes the operation with its own grant handler.
pub fn change_exec_metadata(
    ctl: Handle,
    current: Option<(u64, u64)>,
    change: impl FnOnce() -> Result<(), Errno>,
) -> Result<(), Errno> {
    let token = match current {
        Some((backing, seq)) => match begin(ctl, BEGIN_AUTH, backing, seq, 0, 0, &[]) {
            Ok(token) => Some(token),
            Err(Errno::ENOENT) => None, // The exact monotonic backing id has retired.
            Err(error) => return Err(error),
        },
        None => None,
    };
    let result = change();
    if let Some(token) = token {
        // BEGIN already invalidated older authorization snapshots. No file
        // bytes changed, so FINISH only retires the metadata transaction.
        let finished = finish(ctl, FINISH_ABORT, token, 0, 0);
        result.and(finished.map(|_| ()))
    } else {
        result
    }
}

/// Finish a transaction exactly once; returns the published sequence.
pub fn finish(ctl: Handle, outcome: u32, token: u64, size: u64, count: u64) -> Result<u64, Errno> {
    if !matches!(outcome, FINISH_ABORT | FINISH_COMMIT | FINISH_POISON) {
        return Err(Errno::EINVAL);
    }
    let value = send(&CtlRecord::Finish {
        ctl: ctl.0,
        outcome,
        token,
        size,
        count,
    })?;
    u64::try_from(value).map_err(|_| Errno::EINVAL)
}

/// Read the resident prefix of a backing range, or the next dirty flush page.
#[allow(clippy::too_many_arguments)]
pub fn read_resident(
    ctl: Handle,
    flush: bool,
    id: u64,
    seq: u64,
    offset: u64,
    destination: &mut [u8],
    next: &mut u64,
) -> Result<usize, Errno> {
    let value = send(&CtlRecord::ReadResident {
        ctl: ctl.0,
        mode: u32::from(flush),
        id,
        seq,
        offset,
        len: destination.len() as u64,
        dst: destination.as_mut_ptr() as usize as u64,
        next_out: next as *mut u64 as usize as u64,
    })?;
    Ok(value)
}

/// Stage one page body into the kernel request's backing frame.
pub fn page_bytes_in(request: Handle, token: u64, data: &[u8]) -> Result<(), Errno> {
    let value = send(&CtlRecord::PageBytes {
        request: request.0,
        reserved: 0,
        token,
        data_ptr: data.as_ptr() as usize as u64,
        len: data.len() as u64,
    })?;
    let _ = value;
    Ok(())
}

/// Copy one page body out of the kernel request's backing frame.
pub fn page_bytes_out(request: Handle, token: u64, data: &mut [u8]) -> Result<(), Errno> {
    let value = send(&CtlRecord::PageBytes {
        request: request.0,
        reserved: 0,
        token,
        data_ptr: data.as_mut_ptr() as usize as u64,
        len: data.len() as u64,
    })?;
    let _ = value;
    Ok(())
}

/// Revoke a provider instance terminally.
pub fn revoke(ctl: Handle, errno: u32) -> Result<(), Errno> {
    let value = send(&CtlRecord::Revoke { ctl: ctl.0, errno })?;
    let _ = value;
    Ok(())
}

/// Exact `GRANT` mode constants shared with callers.
pub const MODE_PRIVATE: u32 = GRANT_PRIVATE;
/// Exact `GRANT` shared mode.
pub const MODE_SHARED: u32 = GRANT_SHARED;
/// `BEGIN` write transaction.
pub const TX_WRITE: u32 = BEGIN_WRITE;
/// `BEGIN` resize transaction.
pub const TX_RESIZE: u32 = BEGIN_RESIZE;
/// `BEGIN` flush transaction.
pub const TX_FLUSH: u32 = BEGIN_FLUSH;
/// Abort a transaction.
pub const TX_ABORT: u32 = FINISH_ABORT;
/// Commit a transaction.
pub const TX_COMMIT: u32 = FINISH_COMMIT;
/// Poison the backing.
pub const TX_POISON: u32 = FINISH_POISON;

const _: () = {
    assert!(CTL_REGISTER == 1);
    assert!(CTL_GRANT == 2);
    assert!(CTL_BEGIN == 3);
    assert!(CTL_FINISH == 4);
    assert!(CTL_READ_RESIDENT == 5);
    assert!(CTL_PAGE_BYTES == 6);
    assert!(CTL_REVOKE == 7);
};

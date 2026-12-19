// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native capture operations; old kernels return ENOSYS without a legacy fallback.

use crate::{
    capture_args::Selection,
    capture_live::{BUFFERED_BATCH, Backend},
};
use raven_abi::{errno::Errno, types::clock};
use raven_dtrace_core::{
    capture::{CaptureInfo, CaptureRecord, INFO_BYTES, RECORD_BYTES},
    capture_abi as abi,
};
#[cfg(target_os = "ravenbsd")]
use raven_libc_sys::{arch::syscall6, sys as runtime};
#[cfg(target_os = "none")]
use raven_rt::sys::{self as runtime, syscall6};

/// Native syscall backend, with no target process or filesystem handles.
pub struct CaptureKernel;

fn call(op: usize, args: [usize; 5]) -> Result<usize, Errno> {
    // SAFETY: all buffers are initialized and live across this synchronous trap;
    // the kernel checks subop, privileges, lengths, generation and user ranges.
    Errno::from_ret(unsafe {
        syscall6(
            abi::CAPTURE,
            op,
            args[0],
            args[1],
            args[2],
            args[3],
            args[4],
        )
    })
}

impl Backend for CaptureKernel {
    type Error = Errno;

    fn begin(&mut self, selection: Selection, duration_ms: u64) -> Result<u64, Errno> {
        let (kind, target, flags) = match selection {
            Selection::Pid(pid, follow) => (1, pid, usize::from(follow)),
            Selection::Service(role) => (2, u64::from(role), 0),
        };
        let target = usize::try_from(target).map_err(|_| Errno::EINVAL)?;
        call(abi::BEGIN, [1, kind, target, duration_ms as usize, flags]).map(|id| id as u64)
    }

    fn info(&mut self, generation: u64) -> Result<CaptureInfo, Errno> {
        let mut bytes = [0; INFO_BYTES];
        call(
            abi::INFO,
            [
                generation as usize,
                bytes.as_mut_ptr() as usize,
                INFO_BYTES,
                0,
                0,
            ],
        )?;
        CaptureInfo::decode(&bytes).ok_or(Errno::EPROTO)
    }

    fn read(&mut self, generation: u64, out: &mut [CaptureRecord]) -> Result<usize, Errno> {
        let mut buffer = [[0u8; RECORD_BYTES]; BUFFERED_BATCH];
        let bytes = buffer.get_mut(..out.len()).ok_or(Errno::EINVAL)?;
        let count = call(
            abi::READ,
            [
                generation as usize,
                bytes.as_mut_ptr() as usize,
                bytes.len(),
                RECORD_BYTES,
                0,
            ],
        )?;
        if count > out.len() {
            return Err(Errno::EPROTO);
        }
        for (slot, bytes) in out.iter_mut().zip(bytes.iter()).take(count) {
            *slot = CaptureRecord::decode(bytes).ok_or(Errno::EPROTO)?;
        }
        Ok(count)
    }

    fn seal(&mut self, generation: u64) -> Result<(), Errno> {
        call(abi::SEAL, [generation as usize, 0, 0, 0, 0]).map(|_| ())
    }

    fn end(&mut self, generation: u64) -> Result<(), Errno> {
        call(abi::END, [generation as usize, 0, 0, 0, 0]).map(|_| ())
    }

    fn now_ns(&mut self) -> Result<u64, Errno> {
        let ts = runtime::clock_get(clock::MONOTONIC)?;
        u64::try_from(ts.tv_sec)
            .ok()
            .and_then(|seconds| seconds.checked_mul(1_000_000_000))
            .and_then(|ns| ns.checked_add(u64::try_from(ts.tv_nsec).ok()?))
            .ok_or(Errno::EINVAL)
    }

    fn sleep_ns(&mut self, ns: u64) -> Result<(), Errno> {
        runtime::nanosleep(ns)
    }
}

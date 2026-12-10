// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `ppoll`.

use super::*;
use core::mem::size_of;
#[cfg(target_os = "none")]
use raven_libc_signal::kernel::SysKernel;
#[cfg(target_os = "none")]
use raven_libc_signal::{SigKernel, SigSet, mask, maskops};

/// True when `[address, address + length)` is inside the user address window.
fn user_range(address: usize, length: usize) -> bool {
    raven_libc_platform::poll::validate_user_range(address as u64, length as u64).is_ok()
}

/// The mask-and-wait sequence `ppoll` performs for a caller sigmask.
///
/// The target installs the caller's mask in the kernel, waits, and restores the previous mask on
/// every exit. The kernel delivers an admitted handler on the wait return; the sticky signal
/// wake makes the wait report `EINTR` instead of sleeping (LC-14, FreeBSD
/// `kern_poll_kfds`/`kern_sigprocmask`). The host tests supply the same sequence with a double
/// because the host has no Raven kernel.
trait MaskedWait {
    /// Install `set` and return the previous mask word.
    fn install(&mut self, set: u64) -> Result<u64, raven_libc_platform::Errno>;
    /// Run the wait with the temporary mask installed.
    fn wait(&mut self) -> Result<usize, raven_libc_platform::Errno>;
    /// Restore the previous mask word.
    fn restore(&mut self, old: u64) -> Result<(), raven_libc_platform::Errno>;
}

/// Install `set`, wait, and restore the previous mask on every exit.
fn run_masked_wait<W: MaskedWait>(
    wait: &mut W,
    set: u64,
) -> Result<usize, raven_libc_platform::Errno> {
    let old = wait.install(set)?;
    match wait.wait() {
        Ok(ready) => {
            wait.restore(old)?;
            Ok(ready)
        }
        Err(error) => {
            let _ = wait.restore(old);
            Err(error)
        }
    }
}

/// The kernel-backed masked wait used by the freestanding shell.
#[cfg(target_os = "none")]
struct KernelPoll<'a> {
    records: &'a mut [Pollfd],
    timeout: Option<&'a Timespec>,
    kernel: SysKernel,
}

#[cfg(target_os = "none")]
impl MaskedWait for KernelPoll<'_> {
    fn install(&mut self, set: u64) -> Result<u64, raven_libc_platform::Errno> {
        let requested = mask::set_from_word(set);
        let mut previous = SigSet::empty();
        maskops::sigprocmask(
            &self.kernel,
            raven_libc_abi::generated::signal::SIG_SETMASK,
            Some(&requested),
            Some(&mut previous),
        )
        .map_err(|error| raven_libc_platform::Errno(error.0))?;
        Ok(previous.app_word())
    }

    fn wait(&mut self) -> Result<usize, raven_libc_platform::Errno> {
        raven_libc_platform::poll::ppoll(global(), self.records, self.timeout, None)
    }

    fn restore(&mut self, old: u64) -> Result<(), raven_libc_platform::Errno> {
        let previous = mask::set_from_word(old);
        maskops::sigprocmask(
            &self.kernel,
            raven_libc_abi::generated::signal::SIG_SETMASK,
            Some(&previous),
            None,
        )
        .map_err(|error| raven_libc_platform::Errno(error.0))
    }
}

/// The host build has no Raven kernel; the sequence is still the production shape.
#[cfg(not(target_os = "none"))]
struct HostPoll<'a> {
    records: &'a mut [Pollfd],
    timeout: Option<&'a Timespec>,
}

#[cfg(not(target_os = "none"))]
impl MaskedWait for HostPoll<'_> {
    fn install(&mut self, _set: u64) -> Result<u64, raven_libc_platform::Errno> {
        Ok(0)
    }

    fn wait(&mut self) -> Result<usize, raven_libc_platform::Errno> {
        raven_libc_platform::poll::ppoll(global(), self.records, self.timeout, None)
    }

    fn restore(&mut self, _old: u64) -> Result<(), raven_libc_platform::Errno> {
        Ok(())
    }
}

/// Poll with the caller's signal mask for the duration of the wait.
///
/// On the target the temporary mask is installed in the kernel, so delivery and wake selection
/// use the same `sig_blocked` word as the wait. The previous mask is restored on every exit. A
/// signal that was already pending runs its handler on the mask install return; the kernel keeps
/// that interruption owed to the wait, so `ppoll` returns `EINTR` instead of sleeping.
fn poll_with_mask(
    records: &mut [Pollfd],
    timeout: Option<&Timespec>,
    mask: Option<SigsetT>,
) -> Result<usize, raven_libc_platform::Errno> {
    #[cfg(target_os = "none")]
    {
        if let Some(value) = mask {
            let set = SigSet(value.bytes).app_word();
            let mut poll = KernelPoll {
                records,
                timeout,
                kernel: SysKernel::new(),
            };
            return run_masked_wait(&mut poll, set);
        }
        raven_libc_platform::poll::ppoll(global(), records, timeout, None)
    }
    #[cfg(not(target_os = "none"))]
    {
        let mut poll = HostPoll { records, timeout };
        let set = mask.map_or(0, |value| value.bytes.first().copied().unwrap_or(0));
        run_masked_wait(&mut poll, set)
    }
}

/// Poll with an atomic signal mask.
///
/// # Safety
/// `fds` has `nfds` writable records; `timeout`/`sigmask` are NULL or valid.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn ppoll(
    fds: *mut Pollfd,
    nfds: u64,
    timeout: *const Timespec,
    sigmask: *const SigsetT,
) -> c_int {
    ppoll_with_copy(
        fds,
        nfds,
        timeout,
        sigmask,
        raven_libc_sys::sys::user_copy,
    )
}

/// The `ppoll` shell with its two `USER_COPY` operations supplied by `copy`.
///
/// Production `ppoll` passes [`raven_libc_sys::sys::user_copy`], so the behaviour is the
/// production behaviour by construction; the host tests pass a test-local double to drive the
/// input-snapshot and `revents` copy-out failures. `copy` is the only way this shell touches the
/// caller's record array: the wrapper itself never forms a slice over `fds`.
pub(crate) fn ppoll_with_copy<C>(
    fds: *mut Pollfd,
    nfds: u64,
    timeout: *const Timespec,
    sigmask: *const SigsetT,
    mut copy: C,
) -> c_int
where
    C: FnMut(*mut u8, *const u8, usize) -> Result<(), raven_libc_platform::Errno>,
{
    let count = usize::try_from(nfds).unwrap_or(usize::MAX);
    // FreeBSD `kern_poll`/`kern_poll_kfds` copies the record array and the timespec in, and the
    // sigmask through `kern_sigprocmask`; each bad pointer is EFAULT. This shell copies the
    // record array through `USER_COPY`, so every pointer outside the user window is rejected
    // before the syscall (the donor `(struct pollfd *)-1` case) and an in-window but unmapped
    // page is EFAULT from the kernel fixup instead of a fault in this wrapper.
    let records_valid = count == 0
        || count
            .checked_mul(size_of::<Pollfd>())
            .is_some_and(|bytes| user_range(fds as usize, bytes));
    if !records_valid
        || (!timeout.is_null() && !user_range(timeout as usize, size_of::<Timespec>()))
        || (!sigmask.is_null() && !user_range(sigmask as usize, size_of::<SigsetT>()))
    {
        return ret::int(Err(raven_libc_abi::errno::Errno(
            raven_libc_abi::errno::EFAULT as u16,
        )));
    }
    // The platform rejects more records than its event-queue limit; do it before allocating.
    if count > raven_libc_platform::poll::MAX_POLL_FDS {
        return ret::int(Err(raven_libc_abi::errno::Errno(
            raven_libc_abi::errno::EINVAL as u16,
        )));
    }
    let bytes = match count.checked_mul(size_of::<Pollfd>()) {
        Some(bytes) => bytes,
        None => {
            return ret::int(Err(raven_libc_abi::errno::Errno(
                raven_libc_abi::errno::EFAULT as u16,
            )));
        }
    };
    // Snapshot the caller's array with the fault-safe copy before this shell forms any slice over
    // the application pointer. `USER_COPY` is authoritative; the window check above is only a
    // fast reject for pointers that can never be valid.
    let mut snapshot: Vec<Pollfd> = Vec::new();
    if count != 0 {
        if snapshot.try_reserve_exact(count).is_err() {
            return ret::int(Err(raven_libc_abi::errno::Errno(
                raven_libc_abi::errno::ENOMEM as u16,
            )));
        }
        snapshot.resize(
            count,
            Pollfd {
                fd: 0,
                events: 0,
                revents: 0,
            },
        );
        if let Err(error) = copy(snapshot.as_mut_ptr().cast(), fds.cast(), bytes) {
            return ret::int(Err(map_error(error)));
        }
    }
    // SAFETY: NULL is `None`; otherwise the timespec address passed the user-window check above.
    let timeout = unsafe { timeout.as_ref() };
    // SAFETY: same contract as `timeout`.
    let mask = unsafe { sigmask.as_ref() }.copied();
    let result = poll_with_mask(&mut snapshot, timeout, mask);
    if result.is_ok() && count != 0 {
        // FreeBSD `pollout` copies the `revents` array back; a failed copy-out is EFAULT.
        if let Err(error) = copy(fds.cast(), snapshot.as_ptr().cast(), bytes) {
            return ret::int(Err(map_error(error)));
        }
    }
    ret::platform_int(
        result.map(|ready| c_int::try_from(ready).unwrap_or(c_int::MAX)),
    )
}

#[cfg(test)]
#[path = "ppoll_ut.rs"]
mod tests;

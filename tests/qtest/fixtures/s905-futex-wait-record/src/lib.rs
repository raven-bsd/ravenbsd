// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host conformance runner for the S905 futex wait-record and key-hash contract.
//!
//! The crate compiles the real `kernel/src/syscall/futex.rs` and
//! `kernel/src/sched/wait.rs` against minimal kernel stubs, so allocation
//! behaviour, record reuse and bucket distribution are tested on the host.

#![cfg_attr(not(test), no_std)]
#![cfg(test)]

extern crate alloc;

use alloc::sync::Arc;

/// Kernel log sink; the host test discards it.
#[macro_export]
macro_rules! kprintln {
    ($($argument:tt)*) => {{
        let _ = format_args!($($argument)*);
    }};
}

pub mod sync {
    //! Minimal IRQ-spinlock stub: the host tests never take an interrupt.

    use std::sync::{Mutex, MutexGuard};

    pub struct IrqSpinLock<T>(Mutex<T>);

    impl<T> IrqSpinLock<T> {
        pub const fn new(value: T) -> Self {
            Self(Mutex::new(value))
        }

        pub fn lock(&self) -> MutexGuard<'_, T> {
            match self.0.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            }
        }

        pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
            self.0.try_lock().ok()
        }
    }
}

pub mod memory {
    pub mod paging {
        /// Host tests never set a boot command-line trace flag.
        pub fn cmdline() -> &'static str {
            ""
        }
    }
}

pub mod process {
    use alloc::sync::Arc;

    use raven_abi::errno::Errno;

    use crate::sync::IrqSpinLock;

    pub struct AddressSpace;

    impl AddressSpace {
        pub fn shared_futex_key(&self, _address: u64) -> Result<Option<(u64, u64)>, Errno> {
            Ok(None)
        }
    }

    pub struct Process {
        pub id: u64,
        pub address_space: IrqSpinLock<Option<AddressSpace>>,
    }

    impl Process {
        pub fn new(id: u64) -> Self {
            Self {
                id,
                address_space: IrqSpinLock::new(None),
            }
        }
    }

    static CURRENT: IrqSpinLock<Option<Arc<Process>>> = IrqSpinLock::new(None);

    pub fn current() -> Option<Arc<Process>> {
        CURRENT.lock().clone()
    }

    pub fn set_current(process: Arc<Process>) {
        *CURRENT.lock() = Some(process);
    }

    pub(crate) fn s194_trace() -> bool {
        false
    }
}

pub mod thread {
    use alloc::sync::Arc;

    use crate::process::Process;

    pub struct Thread {
        pub id: u64,
        pub process: Arc<Process>,
    }

    impl Thread {
        pub fn new(id: u64, process: Arc<Process>) -> Self {
            Self { id, process }
        }
    }
}

pub mod syscall {
    pub struct SyscallFrame {
        pub rdi: u64,
        pub rsi: u64,
        pub rdx: u64,
        pub r10: u64,
        pub r8: u64,
    }
}

pub mod usercopy {
    use raven_abi::errno::Errno;
    use raven_usercopy::UserSlice;

    pub fn copy_from_user(destination: &mut [u8], source: UserSlice) -> Result<(), Errno> {
        let length = usize::try_from(source.length()).map_err(|_| Errno::EFAULT)?;
        if length > destination.len() {
            return Err(Errno::EINVAL);
        }
        if length == 0 {
            return Ok(());
        }
        // SAFETY: tests pass the address of a live static word; `UserSlice` already validated the
        // four-byte range.
        unsafe {
            core::ptr::copy_nonoverlapping(
                source.address() as *const u8,
                destination.as_mut_ptr(),
                length,
            );
        }
        Ok(())
    }
}

pub mod time {
    pub fn now_ns() -> u64 {
        0
    }
}

static CURRENT_THREAD: sync::IrqSpinLock<Option<Arc<thread::Thread>>> =
    sync::IrqSpinLock::new(None);

pub fn current_thread() -> Option<Arc<thread::Thread>> {
    CURRENT_THREAD.lock().clone()
}

pub fn set_current_thread(thread: Arc<thread::Thread>) {
    *CURRENT_THREAD.lock() = Some(thread);
}

pub fn begin_block_interruptible() -> Result<u64, raven_abi::errno::Errno> {
    Ok(1)
}

pub fn take_kick() -> bool {
    false
}

pub fn add_sleep(_token: u64, _deadline: u64, _status: isize) {}

pub fn block_current() -> isize {
    0
}

pub fn end_block(_token: u64) {}

pub fn wake(_thread: Arc<thread::Thread>, _token: Option<u64>, _status: isize) -> bool {
    true
}

#[path = "../../../../../kernel/src/sched/wait.rs"]
pub mod wait;

pub mod sched {
    pub use crate::thread;
    pub use crate::wait;
    pub use crate::{
        add_sleep, begin_block_interruptible, block_current, current_thread, end_block, take_kick,
        wake,
    };

    pub mod smp {
        pub mod percpu {
            pub fn note_wait_phase(_phase: usize) {}
        }
    }
}

#[path = "../../../../../kernel/src/syscall/futex.rs"]
pub mod futex;

pub use futex::{dispatch, waiters_len};
pub use process::Process;
pub use sched::wait::WaitQueue;
pub use syscall::SyscallFrame;
pub use thread::Thread;

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;

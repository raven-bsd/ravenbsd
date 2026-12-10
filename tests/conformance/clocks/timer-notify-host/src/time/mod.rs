// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The shell's `time` module root for the host model.

pub mod sys {
    use raven_libc_abi::errno::Errno;
    use raven_libc_abi::structs::Timespec;
    use raven_libc_time::{ClockId, TimeSys};

    /// The model's time seam; the notification tests never read the clock.
    pub struct ShellTime;

    impl TimeSys for ShellTime {
        fn clock_get(&self, _id: ClockId) -> Result<Timespec, Errno> {
            Ok(Timespec::ZERO)
        }

        fn nanosleep(&self, _ns: u64) -> Result<(), Errno> {
            Ok(())
        }

        fn read_file(&self, _path: &[u8], _buf: &mut [u8]) -> Result<usize, Errno> {
            Ok(0)
        }

        fn issetugid(&self) -> bool {
            false
        }
    }
}

#[path = "../../../../../../libc/ravenlibc/crates/raven-libc/src/time/timer_registry.rs"]
pub mod timer_registry;

#[path = "../../../../../../libc/ravenlibc/crates/raven-libc/src/time/timer_create.rs"]
pub mod timer_create;

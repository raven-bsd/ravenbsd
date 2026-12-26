// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S863 `/init`: run many short-lived children that exit while a sibling thread is
//! returning from a futex syscall.
//!
//! Each child reproduces the `rsh -c` thread shape that produced the K700
//! `fault-regs rip=0x40c1bd err=0x14 last_syscall=1` line. The parent keeps
//! spawning children so one boot covers the race; the qtest `[[forbid]]` rules
//! on `fault-regs`/`killed by page fault` decide the result.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![allow(unsafe_code)] // The raw PROC_WAIT syscall below carries a SAFETY comment.

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use raven_abi::types::Handle;
    use raven_initfs::Initfs;
    use raven_rt::entry;
    use raven_rt::println;
    use raven_rt::spawn::{SpawnOptions, spawn};

    /// One `PROC_WAIT` per child; the qtest boot budget covers the whole loop.
    const ROUNDS: usize = 300;
    /// `proc_wait(proc, out_code)`.
    const PROC_WAIT: usize = 0x31;

    entry!(main);

    fn main(_args: raven_rt::Args) -> i32 {
        match run() {
            Ok(()) => {
                println!("proc-ifetch: ok rounds={ROUNDS}");
                0
            }
            Err(step) => {
                println!("proc-ifetch: fail {step}");
                1
            }
        }
    }

    fn run() -> Result<(), &'static str> {
        let image = raven_rt::map_initfs().map_err(|_| "initfs map")?;
        let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
        for round in 0..ROUNDS {
            let child = spawn(
                &initfs,
                "/usr/bin/proc-ifetch-child",
                &SpawnOptions {
                    args: &["proc-ifetch-child"],
                    env: &[],
                },
            )
            .map_err(|_| "spawn")?;
            let code = wait(child)?;
            let _ = raven_rt::sys::handle_close(child);
            // A faulting child is the defect under test; the serial forbid rule
            // reports it. Keep the loop running so one boot covers every round.
            if round % 100 == 0 {
                println!("proc-ifetch: round={round} last_exit={code}");
            }
        }
        Ok(())
    }

    fn wait(child: Handle) -> Result<i32, &'static str> {
        let mut code = 0i32;
        // SAFETY: PROC_WAIT writes one i32 exit code to a live stack slot.
        let result = unsafe {
            raven_rt::sys::syscall2(PROC_WAIT, child.0 as usize, &mut code as *mut i32 as usize)
        };
        if result < 0 {
            return Err("wait");
        }
        Ok(code)
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}

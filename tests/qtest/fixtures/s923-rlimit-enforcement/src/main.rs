// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S923 rlimit-enforcement fixture.
//!
//! The public resource IDs come from the generated libc ABI, never from a private copy:
//!
//! * `cpu-soft` sets `RLIMIT_CPU` to 1 s soft / 2 s hard, installs a `SIGXCPU` handler and burns
//!   user CPU; the handler exits 42, so a stored-but-unenforced limit exits 1 instead.
//! * `cpu-hard` sets `RLIMIT_CPU` to 1 s soft / 1 s hard and burns; the hard limit must terminate
//!   the process with `SIGKILL`.
//! * `as` sets `RLIMIT_AS` to 1 MiB and maps 2 MiB: admission must fail with `ENOMEM`. It then
//!   raises the limit and checks that mapping still works, that `RLIMIT_SBSIZE` is not the
//!   address-space ID, and that the 17th advertised ID (`RLIMIT_VMM` = 16) is accepted.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw syscalls; every block documents its register contract.

use raven_abi::errno::Errno;
use raven_abi::syscall::{SIGACTION, Syscall};
use raven_abi::types::{Handle, clock};
use raven_initfs::Initfs;
use raven_libc_abi::resource::{RLIMIT_AS, RLIMIT_CPU, RLIMIT_SBSIZE, RLIMIT_VMM};
use raven_libc_abi::signal::SIGXCPU;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnError, SpawnOptions, spawn};
use raven_rt::sys::{clock_get, map_anonymous, map_initfs, syscall2, syscall3, yield_now};

entry!(main);

/// Raw `proc_getrlimit(resource, out) -> 0` (kernel `process_ctl.rs`).
const PROC_GETRLIMIT: usize = 0x4E;
/// Raw `proc_setrlimit(resource, cur, max) -> 0` (kernel `process_ctl.rs`).
const PROC_SETRLIMIT: usize = 0x4F;
/// `RLIM_INFINITY` as the kernel stores it.
const INF: u64 = u64::MAX;
/// One page.
const PAGE: usize = 4096;
/// The harness accepts this much user CPU before declaring the signal missing.
const CPU_BUDGET_NS: u64 = 5_000_000_000;

/// The Raven 40-byte `SIGACTION` request (C19).
#[repr(C)]
struct SigAction {
    handler: u64,
    mask: [u64; 2],
    flags: u32,
    _pad: u32,
    restorer: u64,
}

fn checked(raw: isize) -> Result<usize, Errno> {
    Errno::from_ret(raw)
}

fn now_ns() -> u64 {
    match clock_get(clock::MONOTONIC) {
        Ok(timespec) => (timespec.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(timespec.tv_nsec as u64),
        Err(_) => 0,
    }
}

fn install_action(signo: u32, handler: u64) -> Result<(), Errno> {
    let action = SigAction {
        handler,
        mask: [0; 2],
        flags: 0,
        _pad: 0,
        restorer: 0,
    };
    // SAFETY: `SIGACTION` copies the live 40-byte request and accepts a handler address.
    checked(unsafe {
        syscall3(
            SIGACTION,
            signo as usize,
            &action as *const SigAction as usize,
            0,
        )
    })
    .map(|_| ())
}

fn setrlimit(resource: i32, soft: u64, hard: u64) -> Result<(), Errno> {
    // SAFETY: both values are scalar words; the kernel validates the pair.
    checked(unsafe {
        syscall3(
            PROC_SETRLIMIT,
            usize::try_from(resource).unwrap_or(usize::MAX),
            usize::try_from(soft).unwrap_or(usize::MAX),
            usize::try_from(hard).unwrap_or(usize::MAX),
        )
    })
    .map(|_| ())
}

fn getrlimit(resource: i32) -> Result<(u64, u64), Errno> {
    let mut words = [0u64; 2];
    // SAFETY: the kernel writes two u64 words into the live array.
    checked(unsafe {
        syscall2(
            PROC_GETRLIMIT,
            usize::try_from(resource).unwrap_or(usize::MAX),
            words.as_mut_ptr() as usize,
        )
    })?;
    Ok((words[0], words[1]))
}

fn proc_wait(process: Handle) -> Result<i32, Errno> {
    let mut code = -1i32;
    // SAFETY: `PROC_WAIT` takes a process handle and a writable i32 owned by this frame.
    checked(unsafe {
        syscall2(
            Syscall::PROC_WAIT as usize,
            process.0 as usize,
            &mut code as *mut i32 as usize,
        )
    })?;
    Ok(code)
}

fn initfs_image() -> Result<&'static [u8], &'static str> {
    map_initfs().map_err(|_| "initfs map")
}

fn spawn_role(initfs: &Initfs<'_>, role: &str) -> Result<Handle, SpawnError> {
    let args = ["/init", role];
    spawn(
        initfs,
        "/init",
        &SpawnOptions {
            args: &args,
            env: &[],
        },
    )
}

extern "C" fn on_xcpu(_signo: i32) {
    raven_rt::sys::exit(42);
}

/// Burn user CPU until the budget expires; the fixture never returns from a delivered signal.
///
/// A monotonic-clock failure falls back to a fixed spin count so the role cannot hang the qtest.
fn burn(budget_ns: u64) {
    let start = now_ns();
    let mut state = 1u64;
    let mut batches = 0u64;
    loop {
        let mut index = 0u64;
        while index < 100_000 {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            index = index.saturating_add(1);
        }
        core::hint::black_box(state);
        batches = batches.saturating_add(1);
        let expired = if start == 0 {
            batches > 50
        } else {
            now_ns().saturating_sub(start) > budget_ns
        };
        if expired {
            return;
        }
        yield_now();
    }
}

fn role_cpu_soft() -> Result<(), &'static str> {
    install_action(SIGXCPU as u32, on_xcpu as *const () as u64).map_err(|_| "install SIGXCPU")?;
    setrlimit(RLIMIT_CPU, 1, 2).map_err(|_| "set RLIMIT_CPU 1/2")?;
    burn(CPU_BUDGET_NS);
    Err("cpu soft limit did not deliver SIGXCPU")
}

fn role_cpu_hard() -> Result<(), &'static str> {
    setrlimit(RLIMIT_CPU, 1, 1).map_err(|_| "set RLIMIT_CPU 1/1")?;
    burn(CPU_BUDGET_NS);
    Err("cpu hard limit did not terminate")
}

fn role_as() -> Result<(), &'static str> {
    setrlimit(RLIMIT_AS, 1 << 20, 1 << 20).map_err(|_| "set RLIMIT_AS 1 MiB")?;
    let rejected = matches!(map_anonymous(2 * PAGE), Err(Errno::ENOMEM));
    println!("s923: as reject={}", u8::from(rejected));
    setrlimit(RLIMIT_AS, INF, INF).map_err(|_| "raise RLIMIT_AS")?;
    let under = map_anonymous(PAGE).is_ok();
    println!("s923: as under={}", u8::from(under));
    setrlimit(RLIMIT_SBSIZE, 0, 0).map_err(|_| "set RLIMIT_SBSIZE 0")?;
    let independent = map_anonymous(PAGE).is_ok();
    println!("s923: sbsize independent={}", u8::from(independent));
    let id16 = setrlimit(RLIMIT_VMM, 1, 1).is_ok() && matches!(getrlimit(RLIMIT_VMM), Ok((1, 1)));
    println!("s923: id16 accept={}", u8::from(id16));
    if rejected && under && independent && id16 {
        Ok(())
    } else {
        Err("address-space/ID rows failed")
    }
}

fn child_role(role: &str, _image: &'static [u8]) -> i32 {
    let result = match role {
        "cpu-soft" => role_cpu_soft(),
        "cpu-hard" => role_cpu_hard(),
        "as" => role_as(),
        _ => return 2,
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            println!("s923: failed {message}");
            1
        }
    }
}

fn run_child(initfs: &Initfs<'_>, role: &str) -> Result<i32, &'static str> {
    let child = spawn_role(initfs, role).map_err(|_| "spawn role")?;
    let status = proc_wait(child).map_err(|_| "wait role")?;
    let _ = raven_rt::sys::handle_close(child);
    Ok(status)
}

fn main(args: raven_rt::Args) -> i32 {
    let image = match initfs_image() {
        Ok(image) => image,
        Err(message) => {
            println!("s923: failed {message}");
            return 1;
        }
    };
    if let Some(role) = args.get(1) {
        return child_role(role, image);
    }
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => {
            println!("s923: failed initfs parse");
            return 1;
        }
    };
    let mut ok = true;

    let soft = run_child(&initfs, "cpu-soft").unwrap_or(-1);
    let soft_ok = soft == 42;
    println!("s923: cpu-soft={}", u8::from(soft_ok));
    ok &= soft_ok;

    let hard = run_child(&initfs, "cpu-hard").unwrap_or(-1);
    let hard_ok = hard == -(raven_libc_abi::signal::SIGKILL as i32);
    println!("s923: cpu-hard={}", u8::from(hard_ok));
    ok &= hard_ok;

    let address_space = run_child(&initfs, "as").unwrap_or(-1);
    let as_ok = address_space == 0;
    println!("s923: as={}", u8::from(as_ok));
    ok &= as_ok;

    if ok {
        println!("s923: ok");
        0
    } else {
        println!("s923: failed one or more enforcement rows");
        1
    }
}

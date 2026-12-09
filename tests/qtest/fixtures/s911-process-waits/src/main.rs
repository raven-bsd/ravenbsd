// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S911 process-waits fixture.
//!
//! Each role runs in its own session with a farm of unrelated processes alive, so the kernel
//! evidence counters show whether a wait, group signal or session release examined only the
//! affected family/group/session:
//!
//! * `pid`     - one `P_PID` wait: zero candidate-list allocations, one examined entry.
//! * `all`     - two `P_ALL` waits: only the caller's two children are examined.
//! * `group`   - two `P_PGID` waits: only the caller's two group children are examined.
//! * `signal`  - a group signal resolves only the three members of the caller's group.
//! * `session` - the exit release examines only the two members of the caller's session.
//! * `reparent`- the exit reparent walk examines only the caller's two children.
//!
//! The root also keeps a `farm` process with `UNRELATED` idle grandchildren in another session,
//! so the global process count stays well above every expected count.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw syscalls; every block documents its register contract.

use raven_abi::errno::Errno;
use raven_abi::syscall::{SIGACTION, Syscall};
use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnError, SpawnOptions, spawn};
use raven_rt::sys::{map_initfs, nanosleep, syscall0, syscall1, syscall2, syscall3, syscall4, syscall6};

entry!(main);

/// Raw `proc_wait_ex(idtype, id, options, out_status) -> pid`.
const PROC_WAIT_EX: usize = 0x48;
/// Raw `proc_setsid() -> sid`.
const PROC_SETSID: usize = 0x37;
/// Raw `proc_getpgid(pid) -> pgid`.
const PROC_GETPGID: usize = 0x49;
/// Raw `proc_signal(target, signo) -> 0`.
const PROC_SIGNAL: usize = 0x4A;
/// Raw `proc_wait6(idtype, id, options, status, wrusage, siginfo) -> pid`.
const PROC_WAIT6: usize = 0x8E;
/// Raw `proc_handle_info(handle) -> pid`.
const PROC_HANDLE_INFO: usize = 0x3E;
/// `wait6` reports an exited child.
const WEXITED: u32 = 16;
/// `wait6` leaves the status queued for a later reap.
const WNOWAIT: u32 = 8;

/// `P_PID` wait selector.
const P_PID: u32 = 0;
/// `P_PGID` wait selector.
const P_PGID: u32 = 2;
/// `P_ALL` wait selector.
const P_ALL: u32 = 7;
/// Do not block.
const WNOHANG: u32 = 1;
/// Signal used for the group-delivery row (a caught handler in the children).
const GROUP_SIGNAL: u32 = 10;
/// `SIG_IGN` handler value.
const SIG_IGN: u64 = 1;
/// Unrelated idle grandchildren kept alive by the farm.
const UNRELATED: usize = 16;
/// Time a short-lived child needs to reach its exit.
const EXIT_SETTLE_NS: u64 = 200_000_000;
/// Time the farm and the idle children sleep.
const IDLE_NS: u64 = 60_000_000_000;

/// The Raven 40-byte `SIGACTION` request (C19).
#[repr(C)]
struct SigAction {
    handler: u64,
    mask: [u64; 2],
    flags: u32,
    _pad: u32,
    restorer: u64,
}

extern "C" fn exit_42(_signo: i32) {
    raven_rt::sys::exit(42);
}

fn checked(raw: isize) -> Result<usize, Errno> {
    Errno::from_ret(raw)
}

fn setsid() -> Result<(), Errno> {
    // SAFETY: `PROC_SETSID` takes no arguments.
    checked(unsafe { syscall0(PROC_SETSID) }).map(|_| ())
}

fn handle_pid(handle: Handle) -> Result<i32, Errno> {
    // SAFETY: `PROC_HANDLE_INFO` takes a process handle and returns its pid.
    let pid = checked(unsafe { syscall1(PROC_HANDLE_INFO, handle.0 as usize) })?;
    i32::try_from(pid).map_err(|_| Errno::EINVAL)
}

fn group_of(pid: i32) -> Result<i32, Errno> {
    // SAFETY: `PROC_GETPGID` takes a pid; zero means the caller.
    let group = checked(unsafe { syscall1(PROC_GETPGID, pid as usize) })?;
    i32::try_from(group).map_err(|_| Errno::EINVAL)
}

fn wait_ex(idtype: u32, id: i32, options: u32) -> Result<(i32, i32), Errno> {
    let mut status = 0i32;
    // SAFETY: the kernel writes at most one i32 into the live `status` word.
    let pid = checked(unsafe {
        syscall4(
            PROC_WAIT_EX,
            idtype as usize,
            id as usize,
            options as usize,
            &mut status as *mut i32 as usize,
        )
    })?;
    let pid = i32::try_from(pid).map_err(|_| Errno::EINVAL)?;
    Ok((pid, status))
}

fn signal_group(group: i32) -> Result<(), Errno> {
    // SAFETY: a negative target names the process group; the signal value is scalar.
    checked(unsafe {
        syscall2(
            PROC_SIGNAL,
            (-group) as usize,
            GROUP_SIGNAL as usize,
        )
    })
    .map(|_| ())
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

/// `PROC_WAIT` on a process handle; returns the child's exit code.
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

/// Block until `pid` exits without reaping it, so its own exit evidence runs while it is still a
/// session member.
fn wait6_nowait(pid: i32) -> Result<(), Errno> {
    let mut status = 0i32;
    // SAFETY: the kernel writes one i32 into the live `status` word; the two optional output
    // pointers are null, which the ABI skips.
    checked(unsafe {
        syscall6(
            PROC_WAIT6,
            P_PID as usize,
            pid as usize,
            (WEXITED | WNOWAIT) as usize,
            &mut status as *mut i32 as usize,
            0,
            0,
        )
    })
    .map(|_| ())
}

fn reaped_status(status: i32) -> Result<i32, &'static str> {
    if status & 0x7f != 0 {
        return Err("child did not exit normally");
    }
    Ok((status >> 8) & 0xff)
}

fn role_pid(image: &'static [u8]) -> Result<(), &'static str> {
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
    setsid().map_err(|_| "setsid")?;
    let target = spawn_role(&initfs, "short").map_err(|_| "spawn target")?;
    let pid = handle_pid(target).map_err(|_| "target pid")?;
    nanosleep(EXIT_SETTLE_NS).map_err(|_| "settle")?;
    let (reaped, status) = wait_ex(P_PID, pid, WNOHANG).map_err(|_| "pid wait")?;
    if reaped != pid {
        return Err("P_PID wait did not report the target");
    }
    if reaped_status(status)? != 0 {
        return Err("target exit status");
    }
    let _ = raven_rt::sys::handle_close(target);
    println!("s911: pid ok");
    Ok(())
}

fn role_all(image: &'static [u8]) -> Result<(), &'static str> {
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
    setsid().map_err(|_| "setsid")?;
    let first = spawn_role(&initfs, "short").map_err(|_| "spawn first")?;
    let second = spawn_role(&initfs, "short").map_err(|_| "spawn second")?;
    nanosleep(EXIT_SETTLE_NS).map_err(|_| "settle")?;
    for _ in 0..2 {
        let (pid, status) = wait_ex(P_ALL, 0, WNOHANG).map_err(|_| "any-child wait")?;
        if pid <= 0 || reaped_status(status)? != 0 {
            return Err("P_ALL wait did not reap a child");
        }
    }
    let _ = raven_rt::sys::handle_close(first);
    let _ = raven_rt::sys::handle_close(second);
    println!("s911: all ok");
    Ok(())
}

fn role_group(image: &'static [u8]) -> Result<(), &'static str> {
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
    setsid().map_err(|_| "setsid")?;
    let first = spawn_role(&initfs, "short").map_err(|_| "spawn first")?;
    let second = spawn_role(&initfs, "short").map_err(|_| "spawn second")?;
    nanosleep(EXIT_SETTLE_NS).map_err(|_| "settle")?;
    for _ in 0..2 {
        let (pid, status) = wait_ex(P_PGID, 0, WNOHANG).map_err(|_| "group wait")?;
        if pid <= 0 || reaped_status(status)? != 0 {
            return Err("P_PGID wait did not reap a group child");
        }
    }
    let _ = raven_rt::sys::handle_close(first);
    let _ = raven_rt::sys::handle_close(second);
    println!("s911: group ok");
    Ok(())
}

fn role_signal(image: &'static [u8]) -> Result<(), &'static str> {
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
    setsid().map_err(|_| "setsid")?;
    install_action(GROUP_SIGNAL, SIG_IGN).map_err(|_| "ignore signal")?;
    let first = spawn_role(&initfs, "handler").map_err(|_| "spawn first")?;
    let second = spawn_role(&initfs, "handler").map_err(|_| "spawn second")?;
    nanosleep(EXIT_SETTLE_NS).map_err(|_| "settle")?;
    let group = group_of(0).map_err(|_| "own group")?;
    signal_group(group).map_err(|_| "group signal")?;
    nanosleep(EXIT_SETTLE_NS).map_err(|_| "signal settle")?;
    for _ in 0..2 {
        let (pid, status) = wait_ex(P_ALL, 0, WNOHANG).map_err(|_| "signal reap")?;
        if pid <= 0 || reaped_status(status)? != 42 {
            return Err("group signal did not reach every child");
        }
    }
    let _ = raven_rt::sys::handle_close(first);
    let _ = raven_rt::sys::handle_close(second);
    println!("s911: signal ok");
    Ok(())
}

fn role_session(image: &'static [u8]) -> Result<(), &'static str> {
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
    setsid().map_err(|_| "setsid")?;
    let child = spawn_role(&initfs, "short").map_err(|_| "spawn child")?;
    let _ = handle_pid(child).map_err(|_| "child pid")?;
    nanosleep(EXIT_SETTLE_NS).map_err(|_| "settle")?;
    // Leave the exited child unreaped: the exit release must still see only this session's two
    // members, and the zombie is not a live holder.
    println!("s911: session ok");
    Ok(())
}

fn role_reparent(image: &'static [u8]) -> Result<(), &'static str> {
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
    setsid().map_err(|_| "setsid")?;
    let first = spawn_role(&initfs, "idle").map_err(|_| "spawn first")?;
    let second = spawn_role(&initfs, "idle").map_err(|_| "spawn second")?;
    let _ = handle_pid(first).map_err(|_| "first pid")?;
    let _ = handle_pid(second).map_err(|_| "second pid")?;
    nanosleep(EXIT_SETTLE_NS).map_err(|_| "settle")?;
    // The exit reparent walk runs with both children still live.
    println!("s911: reparent ok");
    Ok(())
}

fn role_farm(image: &'static [u8]) -> Result<(), &'static str> {
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
    setsid().map_err(|_| "setsid")?;
    let mut spawned = 0usize;
    while spawned < UNRELATED {
        let child = spawn_role(&initfs, "idle").map_err(|_| "spawn idle")?;
        let _ = handle_pid(child).map_err(|_| "idle pid")?;
        spawned = spawned.saturating_add(1);
    }
    nanosleep(IDLE_NS).map_err(|_| "farm sleep")?;
    Ok(())
}

fn role_idle() -> Result<(), &'static str> {
    nanosleep(IDLE_NS).map_err(|_| "idle sleep")?;
    Ok(())
}

fn role_handler() -> Result<(), &'static str> {
    install_action(GROUP_SIGNAL, exit_42 as *const () as u64).map_err(|_| "install handler")?;
    nanosleep(IDLE_NS).map_err(|_| "handler sleep")?;
    Ok(())
}

fn child_role(role: &str, image: &'static [u8]) -> i32 {
    let result = match role {
        "farm" => role_farm(image),
        "idle" => role_idle(),
        "handler" => role_handler(),
        "pid" => role_pid(image),
        "all" => role_all(image),
        "group" => role_group(image),
        "signal" => role_signal(image),
        "session" => role_session(image),
        "reparent" => role_reparent(image),
        "short" => Ok(()),
        _ => return 2,
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            println!("s911: failed {message}");
            1
        }
    }
}

fn main(args: raven_rt::Args) -> i32 {
    let image = match initfs_image() {
        Ok(image) => image,
        Err(message) => {
            println!("s911: failed {message}");
            return 1;
        }
    };
    if let Some(role) = args.get(1) {
        return child_role(role, image);
    }
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => {
            println!("s911: failed initfs parse");
            return 1;
        }
    };
    let farm = match spawn_role(&initfs, "farm") {
        Ok(farm) => farm,
        Err(_) => {
            println!("s911: failed farm spawn");
            return 1;
        }
    };
    let _ = handle_pid(farm);
    nanosleep(100_000_000).ok();
    for role in ["pid", "all", "group", "signal", "session", "reparent"] {
        let child = match spawn_role(&initfs, role) {
            Ok(child) => child,
            Err(_) => {
                println!("s911: failed role spawn {role}");
                return 1;
            }
        };
        let pid = handle_pid(child).unwrap_or(-1);
        if pid <= 0 || wait6_nowait(pid).is_err() {
            println!("s911: failed role observe {role}");
            return 1;
        }
        // Let the role finish its own exit evidence before the handle wait reaps it.
        nanosleep(250_000_000).ok();
        if proc_wait(child).unwrap_or(-1) != 0 {
            println!("s911: failed role wait {role}");
            return 1;
        }
        let _ = raven_rt::sys::handle_close(child);
    }
    println!("s911: ok");
    0
}

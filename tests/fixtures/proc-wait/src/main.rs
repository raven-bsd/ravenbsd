// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! K563 wait/reap contract fixture.
//!
//! Proves the POSIX `waitpid`/`waitpid(-1)` rows the kernel audit listed as partial:
//! `WNOHANG` on a live child returns 0 at once, `WNOHANG` on an exited child returns its pid
//! and status, two children that exit together are both reaped with their own statuses in
//! either order, a second wait on a reaped pid is `ECHILD`, and no exit status is lost when
//! the reap races the exit.
//!
//! The fixture is PID 1. Every child is a forked copy of this image with its own thread; the
//! SHARED control page inherited across `PROC_FORK` is the release barrier, so a pair leaves
//! the barrier in the same instant and their exits overlap with the parent's first reap.

#![no_std]
#![no_main]

#[path = "common.rs"]
mod common;

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

use common::*;

entry!(main);

const CONTROL: usize = 0x4000_0000;

const SLOT_A_READY: usize = 0;
const SLOT_B_READY: usize = 1;
const SLOT_RELEASE: usize = 2;
const SLOT_LIVE_READY: usize = 3;
const SLOT_LIVE_EXIT: usize = 4;
const SLOT_QUICK_READY: usize = 5;

const MODE_PAIR_A: usize = 1;
const MODE_PAIR_B: usize = 2;
const MODE_LIVE: usize = 3;
const MODE_QUICK: usize = 4;
const MODE_PROBE: usize = 5;

const EXIT_A: i32 = 3 << 8;
const EXIT_B: i32 = 4 << 8;
const EXIT_LIVE: i32 = 5 << 8;
const EXIT_QUICK: i32 = 6 << 8;

const PAIR_ROUNDS: usize = 16;

fn slot(index: usize) -> usize {
    CONTROL + index * 8
}

fn wait_slot(index: usize) -> Option<u64> {
    for _ in 0..5000 {
        let value = read64(slot(index));
        if value != 0 {
            return Some(value);
        }
        sleep_ms();
    }
    None
}

fn fork_thread(mode: usize) -> Result<usize, Errno> {
    let child = proc_fork(Handle::SELF_PROC)?;
    let pid = handle_info(child)?;
    thread_create(child, child_entry as *const () as usize, stack_top(), mode)?;
    Ok(pid)
}

extern "C" fn child_entry(mode: usize) -> ! {
    match mode {
        MODE_PAIR_A => {
            write64(slot(SLOT_A_READY), 1);
            spin_until(SLOT_RELEASE);
            sys::exit(EXIT_A >> 8)
        }
        MODE_PAIR_B => {
            write64(slot(SLOT_B_READY), 1);
            spin_until(SLOT_RELEASE);
            sys::exit(EXIT_B >> 8)
        }
        MODE_LIVE => {
            write64(slot(SLOT_LIVE_READY), 1);
            spin_until(SLOT_LIVE_EXIT);
            sys::exit(EXIT_LIVE >> 8)
        }
        MODE_QUICK => {
            write64(slot(SLOT_QUICK_READY), 1);
            sys::exit(EXIT_QUICK >> 8)
        }
        MODE_PROBE => sys::exit(0),
        _ => sys::exit(99),
    }
}

fn spin_until(index: usize) {
    while read64(slot(index)) == 0 {
        sleep_ms();
    }
}

fn wait_status(idtype: usize, id: i32, options: usize) -> Result<(usize, i32), Errno> {
    let mut status = 0i32;
    wait_ex(idtype, id, options, &mut status).map(|pid| (pid, status))
}

/// Wait on a specific pid and check its exact exit code.
fn expect_exit(pid: usize, code: i32, step: &'static str) -> bool {
    match wait_status(P_PID, pid as i32, 0) {
        Ok((waited, status)) if waited == pid && status == code => true,
        _ => {
            println!("proc-wait: fail {step} pid={pid}");
            false
        }
    }
}

/// A reaped pid must leave the registry: any further wait is `ECHILD`, never a second status.
fn expect_reaped(pid: usize, step: &'static str) -> bool {
    if wait_status(P_PID, pid as i32, WNOHANG) != Err(Errno::ECHILD) {
        println!("proc-wait: fail second-wait {step} pid={pid}");
        return false;
    }
    true
}

fn probe() -> bool {
    let Ok(pid) = fork_thread(MODE_PROBE) else {
        return false;
    };
    expect_exit(pid, 0, "probe") && expect_reaped(pid, "probe")
}

fn wait_live_wnohang() -> bool {
    let live = match fork_thread(MODE_LIVE) {
        Ok(pid) => pid,
        Err(_) => {
            println!("proc-wait: fail fork-live");
            return false;
        }
    };
    if wait_slot(SLOT_LIVE_READY).is_none() {
        println!("proc-wait: fail live-ready");
        return false;
    }
    // The child is running and parked on the release slot: WNOHANG must return 0 at once.
    if wait_status(P_PID, live as i32, WNOHANG) != Ok((0, 0)) {
        println!("proc-wait: fail nohang-live pid={live}");
        return false;
    }
    if pid_info(live as i32).is_err() {
        println!("proc-wait: fail nohang-reaped-live pid={live}");
        return false;
    }
    write64(slot(SLOT_LIVE_EXIT), 1);
    expect_exit(live, EXIT_LIVE, "nohang-live-exit") && expect_reaped(live, "nohang-live")
}

fn wait_exited_wnohang() -> bool {
    let quick = match fork_thread(MODE_QUICK) {
        Ok(pid) => pid,
        Err(_) => {
            println!("proc-wait: fail fork-quick");
            return false;
        }
    };
    if wait_slot(SLOT_QUICK_READY).is_none() {
        println!("proc-wait: fail quick-ready");
        return false;
    }
    // PROC_PID_INFO is ESRCH once the process is terminal, so this proves the child has
    // exited and is still an unreaped status before the single WNOHANG call below.
    let mut exited = false;
    for _ in 0..5000 {
        if pid_info(quick as i32) == Err(Errno::ESRCH) {
            exited = true;
            break;
        }
        sleep_ms();
    }
    if !exited {
        println!("proc-wait: fail quick-exit pid={quick}");
        return false;
    }
    match wait_status(P_PID, quick as i32, WNOHANG) {
        Ok((waited, status)) if waited == quick && status == EXIT_QUICK => {}
        _ => {
            println!("proc-wait: fail nohang-exited pid={quick}");
            return false;
        }
    }
    expect_reaped(quick, "nohang-exited")
}

/// One simultaneous-exit round: both children leave the barrier together; the parent reaps
/// them with two `waitpid(-1)` calls and checks the unordered pid/status set.
fn pair_round(round: usize) -> bool {
    write64(slot(SLOT_A_READY), 0);
    write64(slot(SLOT_B_READY), 0);
    write64(slot(SLOT_RELEASE), 0);
    let a = match fork_thread(MODE_PAIR_A) {
        Ok(pid) => pid,
        Err(_) => {
            println!("proc-wait: fail fork-a round={round}");
            return false;
        }
    };
    let b = match fork_thread(MODE_PAIR_B) {
        Ok(pid) => pid,
        Err(_) => {
            println!("proc-wait: fail fork-b round={round}");
            return false;
        }
    };
    if wait_slot(SLOT_A_READY).is_none() || wait_slot(SLOT_B_READY).is_none() {
        println!("proc-wait: fail pair-ready round={round}");
        return false;
    }
    // Release both children in the same instant, then reap while their exits overlap.
    write64(slot(SLOT_RELEASE), 1);
    let first = match wait_status(P_ALL, 0, 0) {
        Ok((pid, status)) => (pid, status),
        Err(_) => {
            println!("proc-wait: fail pair-first round={round}");
            return false;
        }
    };
    let second = match wait_status(P_ALL, 0, 0) {
        Ok((pid, status)) => (pid, status),
        Err(_) => {
            println!(
                "proc-wait: fail pair-second round={round} first={}",
                first.0
            );
            return false;
        }
    };
    let expected = |pid: usize, status: i32| {
        (pid == a && status == EXIT_A && second.0 == b && second.1 == EXIT_B)
            || (pid == b && status == EXIT_B && second.0 == a && second.1 == EXIT_A)
    };
    if !expected(first.0, first.1) {
        println!(
            "proc-wait: fail pair-status round={round} a={a} b={b} first={} second={}",
            first.0, second.0
        );
        return false;
    }
    if wait_status(P_ALL, 0, WNOHANG) != Err(Errno::ECHILD) {
        println!("proc-wait: fail pair-echild round={round}");
        return false;
    }
    expect_reaped(a, "pair-a") && expect_reaped(b, "pair-b")
}

fn main(_args: raven_rt::Args) -> i32 {
    if control_page().is_none() {
        println!("proc-wait: fail control");
        return 1;
    }
    if !probe() {
        println!("proc-wait: fail baseline-probe");
        return 1;
    }
    if !wait_live_wnohang() {
        println!("proc-wait: fail nohang-live-row");
        return 1;
    }
    if !wait_exited_wnohang() {
        println!("proc-wait: fail nohang-exited-row");
        return 1;
    }
    for round in 0..PAIR_ROUNDS {
        if !pair_round(round) {
            println!("proc-wait: fail pair round={round}");
            return 1;
        }
    }
    println!("proc-wait: nohang=1");
    println!("proc-wait: pair={PAIR_ROUNDS} reaped=2 echild=1");
    println!("proc-wait: ok");
    0
}

#[cfg(not(target_os = "none"))]
fn main() {}

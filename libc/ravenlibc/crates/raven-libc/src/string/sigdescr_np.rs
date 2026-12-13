// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `sigdescr_np(3)`: the signal description string.
// RavenBSD: derived from freebsd:lib/libc/gen/siglist.c @ 133344405f532bd54ff3629a77d4c4e062f01fdb
//!
//! The descriptions are the FreeBSD `lib/libc/gen/siglist.c` `sys_siglist`
//! table (`freebsd=133344405f532bd54ff3629a77d4c4e062f01fdb`), matched by
//! Raven signal number.

use core::ffi::{c_char, c_int};
use core::ptr;

const HUP: &[u8] = b"Hangup\0";
const INT: &[u8] = b"Interrupt\0";
const QUIT: &[u8] = b"Quit\0";
const ILL: &[u8] = b"Illegal instruction\0";
const TRAP: &[u8] = b"Trace/BPT trap\0";
const ABRT: &[u8] = b"Abort trap\0";
const EMT: &[u8] = b"EMT trap\0";
const FPE: &[u8] = b"Floating point exception\0";
const KILL: &[u8] = b"Killed\0";
const BUS: &[u8] = b"Bus error\0";
const SEGV: &[u8] = b"Segmentation fault\0";
const SYS: &[u8] = b"Bad system call\0";
const PIPE: &[u8] = b"Broken pipe\0";
const ALRM: &[u8] = b"Alarm clock\0";
const TERM: &[u8] = b"Terminated\0";
const URG: &[u8] = b"Urgent I/O condition\0";
const STOP: &[u8] = b"Suspended (signal)\0";
const TSTP: &[u8] = b"Suspended\0";
const CONT: &[u8] = b"Continued\0";
const CHLD: &[u8] = b"Child exited\0";
const TTIN: &[u8] = b"Stopped (tty input)\0";
const TTOU: &[u8] = b"Stopped (tty output)\0";
const IO: &[u8] = b"I/O possible\0";
const XCPU: &[u8] = b"Cputime limit exceeded\0";
const XFSZ: &[u8] = b"Filesize limit exceeded\0";
const VTALRM: &[u8] = b"Virtual timer expired\0";
const PROF: &[u8] = b"Profiling timer expired\0";
const WINCH: &[u8] = b"Window size changes\0";
const INFO: &[u8] = b"Information request\0";
const USR1: &[u8] = b"User defined signal 1\0";
const USR2: &[u8] = b"User defined signal 2\0";

/// The signal description, or NULL for an unknown signal.
#[unsafe(no_mangle)]
pub extern "C" fn sigdescr_np(sig: c_int) -> *const c_char {
    let text = match sig {
        raven_libc_abi::signal::SIGHUP => HUP,
        raven_libc_abi::signal::SIGINT => INT,
        raven_libc_abi::signal::SIGQUIT => QUIT,
        raven_libc_abi::signal::SIGILL => ILL,
        raven_libc_abi::signal::SIGTRAP => TRAP,
        raven_libc_abi::signal::SIGABRT => ABRT,
        raven_libc_abi::signal::SIGEMT => EMT,
        raven_libc_abi::signal::SIGFPE => FPE,
        raven_libc_abi::signal::SIGKILL => KILL,
        raven_libc_abi::signal::SIGBUS => BUS,
        raven_libc_abi::signal::SIGSEGV => SEGV,
        raven_libc_abi::signal::SIGSYS => SYS,
        raven_libc_abi::signal::SIGPIPE => PIPE,
        raven_libc_abi::signal::SIGALRM => ALRM,
        raven_libc_abi::signal::SIGTERM => TERM,
        raven_libc_abi::signal::SIGURG => URG,
        raven_libc_abi::signal::SIGSTOP => STOP,
        raven_libc_abi::signal::SIGTSTP => TSTP,
        raven_libc_abi::signal::SIGCONT => CONT,
        raven_libc_abi::signal::SIGCHLD => CHLD,
        raven_libc_abi::signal::SIGTTIN => TTIN,
        raven_libc_abi::signal::SIGTTOU => TTOU,
        raven_libc_abi::signal::SIGIO => IO,
        raven_libc_abi::signal::SIGXCPU => XCPU,
        raven_libc_abi::signal::SIGXFSZ => XFSZ,
        raven_libc_abi::signal::SIGVTALRM => VTALRM,
        raven_libc_abi::signal::SIGPROF => PROF,
        raven_libc_abi::signal::SIGWINCH => WINCH,
        raven_libc_abi::signal::SIGINFO => INFO,
        raven_libc_abi::signal::SIGUSR1 => USR1,
        raven_libc_abi::signal::SIGUSR2 => USR2,
        _ => return ptr::null(),
    };
    text.as_ptr().cast()
}

#[cfg(test)]
#[path = "sigdescr_np_ut.rs"]
mod tests;

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native syscall names and the path-argument source for the syscall provider (K600-150).
//!
//! The table mirrors `crates/raven-abi/src/syscall.rs` and the raw kernel constants. Raven's
//! libc implements the POSIX path calls (`openat`, `access`, `stat`, `unlink`, `chdir`,
//! `readlink`) in `raven-libc-platform` on top of the native `open` and scheme `call`; the kernel
//! path arguments are therefore `open` (a direct string) and `execve` (a string inside the exec
//! request). No donor code is copied: FreeBSD `usr.bin/truss` `print_arg`/`print_str` and
//! `sys/kern/sys_process.c` were read for the bounded-string behaviour only.

/// Where the kernel finds the path string of a syscall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathSource {
    /// The syscall takes no path.
    None,
    /// The path is a NUL-terminated user string in this argument register.
    Arg(u8),
    /// The path is the `path`/`path_len` pair inside an `execve` request.
    ExecRequest,
}

/// One native syscall the tracer can name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyscallInfo {
    /// Native syscall number.
    pub number: u32,
    /// Lower-case name printed by the consumer.
    pub name: &'static str,
    /// Where the first path argument lives.
    pub path: PathSource,
}

const fn entry(number: u32, name: &'static str) -> SyscallInfo {
    SyscallInfo {
        number,
        name,
        path: PathSource::None,
    }
}

const fn pathed(number: u32, name: &'static str, arg: u8) -> SyscallInfo {
    SyscallInfo {
        number,
        name,
        path: PathSource::Arg(arg),
    }
}

/// Every native syscall number the kernel dispatches.
pub const SYSCALLS: &[SyscallInfo] = &[
    entry(0x01, "exit"),
    entry(0x02, "yield"),
    entry(0x03, "debug_write"),
    entry(0x04, "clock_get"),
    entry(0x05, "nanosleep"),
    entry(0x06, "uname"),
    entry(0x07, "debug_read"),
    entry(0x08, "getrandom"),
    entry(0x09, "clock_set"),
    entry(0x0b, "trace_set"),
    entry(0x0c, "record_lock"),
    pathed(0x0d, "chroot", 0),
    entry(0x0e, "klog_read"),
    entry(0x20, "thread_create"),
    entry(0x21, "thread_exit"),
    entry(0x22, "futex"),
    entry(0x23, "thread_set_tls"),
    entry(0x24, "thread_self"),
    entry(0x25, "thread_exit_ex"),
    entry(0x26, "robust_list_set"),
    entry(0x30, "proc_create"),
    entry(0x31, "proc_wait"),
    entry(0x32, "proc_terminate"),
    entry(0x33, "proc_namespace"),
    entry(0x34, "proc_set_personality"),
    entry(0x35, "proc_self_info"),
    entry(0x36, "proc_setpgid"),
    entry(0x37, "proc_setsid"),
    entry(0x38, "proc_setcred"),
    entry(0x39, "proc_fork"),
    entry(0x3a, "proc_pid_info"),
    entry(0x3b, "proc_setcred_ex"),
    entry(0x3c, "proc_cred_info"),
    entry(0x3d, "proc_getgroups"),
    entry(0x3e, "proc_handle_info"),
    entry(0x3f, "proc_exec_cred"),
    entry(0x40, "map"),
    entry(0x41, "unmap"),
    entry(0x42, "protect"),
    entry(0x43, "memobj_create"),
    entry(0x44, "msync"),
    entry(0x45, "proc_set_command"),
    entry(0x46, "proc_reboot"),
    entry(0x47, "proc_umask"),
    entry(0x48, "proc_wait_ex"),
    entry(0x49, "proc_getpgid"),
    entry(0x4a, "proc_signal"),
    entry(0x4b, "proc_sigrecv"),
    entry(0x4c, "proc_times"),
    entry(0x4d, "proc_getrusage"),
    entry(0x4e, "proc_getrlimit"),
    entry(0x4f, "proc_setrlimit"),
    entry(0x50, "handle_close"),
    entry(0x51, "handle_dup"),
    entry(0x52, "handle_transfer"),
    entry(0x53, "handle_revoke"),
    entry(0x54, "handle_copy"),
    entry(0x55, "handle_transfer_file"),
    entry(0x58, "evq_create"),
    entry(0x59, "evq_ctl"),
    entry(0x5a, "evq_wait"),
    entry(0x5b, "timer_create"),
    entry(0x5c, "event_create"),
    entry(0x5d, "event_signal"),
    entry(0x5e, "timer_set"),
    entry(0x60, "scheme_register"),
    pathed(0x61, "open", 0),
    entry(0x62, "read"),
    entry(0x63, "write"),
    entry(0x64, "close"),
    entry(0x65, "dup"),
    entry(0x66, "fstat"),
    entry(0x67, "call"),
    entry(0x68, "recv"),
    entry(0x69, "send"),
    SyscallInfo {
        number: 0x6a,
        name: "execve",
        path: PathSource::ExecRequest,
    },
    entry(0x6b, "pread"),
    entry(0x6c, "pwrite"),
    entry(0x6d, "seek"),
    entry(0x6e, "pipe"),
    entry(0x70, "mmio_create"),
    entry(0x71, "boot_blob"),
    entry(0x72, "dma_alloc"),
    entry(0x73, "dma_info"),
    entry(0x74, "irq_create"),
    entry(0x75, "irq_wait"),
    entry(0x76, "irq_ack"),
    entry(0x78, "getpriority"),
    entry(0x79, "setpriority"),
    entry(0x7a, "nice"),
    entry(0x7b, "sched_get_priority_max"),
    entry(0x7c, "sched_get_priority_min"),
    entry(0x7d, "sched_setscheduler"),
    entry(0x7e, "sched_getscheduler"),
    entry(0x81, "thread_kick"),
    entry(0x83, "proc_creation_context"),
    entry(0x85, "proc_sigrecv_ex"),
    entry(0x86, "proc_sigqueue"),
    entry(0x87, "sigaction"),
    entry(0x88, "sigprocmask"),
    entry(0x89, "sigaltstack"),
    entry(0x8a, "thread_sigqueue"),
    entry(0x8b, "sigpending"),
    entry(0x8c, "sigwait"),
    entry(0x8d, "proc_delegate"),
    entry(0x99, "observe"),
    entry(0x100, "pager_supply"),
    entry(0x102, "vfs_path_ctl"),
    entry(0x104, "open_node"),
    entry(0x110, "duplex_pair"),
    entry(0x111, "duplex_shutdown"),
    entry(0x112, "duplex_sendmsg"),
    entry(0x113, "duplex_recvmsg"),
    entry(0x114, "duplex_peercred"),
    entry(0x1e0, "proc_ctty_set"),
    entry(0x1e1, "proc_ctty_get"),
    entry(0x1e2, "proc_ctty_set_fg"),
    entry(0x1e3, "proc_ctty_handle"),
];

/// The table entry for a native syscall number.
#[must_use]
pub fn info(number: u32) -> Option<&'static SyscallInfo> {
    SYSCALLS.iter().find(|info| info.number == number)
}

/// The lower-case name of a native syscall, or `"unknown"`.
#[allow(dead_code)] // the consumer crate renders the name; the kernel only needs the path source
#[must_use]
pub fn name(number: u32) -> &'static str {
    info(number).map_or("unknown", |info| info.name)
}

/// Where the first path argument of a syscall lives.
#[must_use]
pub fn path_source(number: u32) -> PathSource {
    info(number).map_or(PathSource::None, |info| info.path)
}

#[cfg(test)]
#[path = "syscall_ut.rs"]
mod tests;

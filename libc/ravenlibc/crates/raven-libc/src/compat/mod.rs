// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The C-ABI exports of `raven-libc-compat` (ticket C65, `17` section 13 `LC-Wn-shell-<hdr>`).
//!
//! One module per exported symbol (or alias group); the file name is the symbol. Every body is
//! `unsafe` because it converts C pointers to slices, and every block carries a `// SAFETY:`
//! comment. The logic lives in `raven-libc-compat`; this shell only owns the C types, the
//! static buffers the C APIs return and the `errno` writes.
//!
//! The shell is class `U` of `17` section 1. `malloc`/`free` are declared here because the
//! allocator crate (`raven-libc-malloc`, C60+) provides the symbols at final link, not as Rust
//! items. The tty/process helpers declare the platform C entry points for the same reason;
//! C60 owns their final wiring.

#![allow(
    missing_docs,
    dead_code,
    unused_imports,
    unused_unsafe,
    unused_variables,
    unused_mut,
    // The C-ABI glue is pointer arithmetic over caller buffers; the safety argument of every
    // block is the C contract stated on its function. `libc-lint unsafe-scope` still confines
    // `unsafe` to this directory.
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc,
    clippy::deref_addrof,
    clippy::byte_char_slices,
    clippy::collapsible_if,
    clippy::manual_c_str_literals,
    clippy::needless_return,
    clippy::redundant_closure,
    clippy::unnecessary_cast,
    clippy::let_and_return
)]

use core::ffi::{c_char, c_int, c_void};

#[cfg(target_os = "none")]
pub(crate) mod k602;

#[cfg(target_os = "none")]
pub(crate) mod directio;
#[cfg(target_os = "none")]
pub(crate) mod getpagesizes;
#[cfg(target_os = "none")]
pub(crate) mod klogctl;
#[cfg(target_os = "none")]
pub(crate) mod mount;
#[cfg(target_os = "none")]
pub(crate) mod pthread_set_name_np;
pub(crate) mod raven_va_ptrace;
#[cfg(target_os = "none")]
pub(crate) mod reboot;
#[cfg(target_os = "none")]
#[path = "swapon.rs"]
pub(crate) mod swap;
#[cfg(target_os = "none")]
#[path = "raven_va_ulimit.rs"]
pub(crate) mod ulimit;

#[cfg(all(test, not(target_os = "none")))]
#[path = "../netdb/ether_hostton.rs"]
pub(crate) mod ether_hostton_host;

pub(crate) mod adjtime;
pub(crate) mod getdtablecount;
pub(crate) mod utmpname;

// The single source of truth for native errno values is the generated ABI table. The shell must
// not carry its own numbers: the Linux numbering it used to duplicate (ENOSYS 38, ENAMETOOLONG
// 36) collides with the native table (ENOTSOCK 38, ENAMETOOLONG 63, ENOSYS 78).
pub(crate) use raven_libc_abi::errno::{
    EINVAL, ENAMETOOLONG, ENOENT, ENOMEM, ENOSPC, ENOSYS, ENOTTY, ERANGE,
};

unsafe extern "C" {
    /// The libc allocator (implemented by the malloc crate).
    pub(crate) fn malloc(size: usize) -> *mut c_void;
    /// The libc deallocator.
    pub(crate) fn free(pointer: *mut c_void);
    /// The errno cell accessor (C39).
    pub(crate) fn __errno_location() -> *mut c_int;
}

/// Set `errno`.
pub(crate) unsafe fn set_errno(value: c_int) {
    // The shell's `__errno_location` returns this same cell; write it directly so a host unit
    // test observes exactly the value the target would.
    crate::ffi::errno::set_raw(value);
}

/// Return the C failure value with `ENOSYS` set, for the unimplemented pty entry points.
pub(crate) fn unsupported() -> c_int {
    // SAFETY: `__errno_location` returns this thread's valid errno cell.
    unsafe { set_errno(ENOSYS) };
    -1
}

/// Return the C failure value with `error` set.
pub(crate) fn fail(error: raven_libc_abi::errno::Errno) -> c_int {
    // SAFETY: `__errno_location` returns this thread's valid errno cell.
    unsafe { set_errno(c_int::from(error.0)) };
    -1
}

/// The length of a NUL-terminated C string, bounded by `max`.
pub(crate) unsafe fn c_len(pointer: *const c_char, max: usize) -> usize {
    let mut length = 0usize;
    while length < max {
        // SAFETY: the caller guarantees `pointer` points to at least `length + 1` readable bytes.
        if unsafe { *pointer.add(length) } == 0 {
            break;
        }
        length = length.wrapping_add(1);
    }
    length
}

/// A C string as a byte slice (bounded by `max`).
pub(crate) unsafe fn c_bytes<'a>(pointer: *const c_char, max: usize) -> &'a [u8] {
    if pointer.is_null() {
        return &[];
    }
    // SAFETY: the caller guarantees at least `max` readable bytes or a NUL.
    let length = unsafe { c_len(pointer, max) };
    // SAFETY: `length` bytes were just read as readable and non-NUL.
    unsafe { core::slice::from_raw_parts(pointer.cast::<u8>(), length) }
}

/// A caller's writable buffer.
pub(crate) unsafe fn out_bytes<'a>(pointer: *mut c_char, length: usize) -> &'a mut [u8] {
    // SAFETY: the caller promises `length` writable bytes at `pointer`.
    unsafe { core::slice::from_raw_parts_mut(pointer.cast::<u8>(), length) }
}

/// Write `data` and a NUL to a C buffer (the caller guarantees `data.len() + 1` bytes).
pub(crate) unsafe fn write_cstr(pointer: *mut c_char, data: &[u8]) {
    // SAFETY: the caller promises `data.len() + 1` writable bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(data.as_ptr(), pointer.cast::<u8>(), data.len());
        *pointer.add(data.len()) = 0;
    }
}

/// Allocate a C copy of `data` plus a NUL, or null.
pub(crate) unsafe fn alloc_cstr(data: &[u8]) -> *mut c_char {
    // SAFETY: `malloc` is the libc allocator; the size is `data.len() + 1`.
    let pointer = unsafe { malloc(data.len().wrapping_add(1)) }.cast::<c_char>();
    if pointer.is_null() {
        return pointer;
    }
    // SAFETY: the allocation is `data.len() + 1` bytes.
    unsafe { write_cstr(pointer, data) };
    pointer
}

/// The maximum length of a C string the shell accepts from a caller (1 MiB, ticket 4.1).
pub(crate) const MAX_CSTR: usize = 1024 * 1024;

/// The maximum size of a caller buffer the shell copies a name into.
pub(crate) const MAX_NAME: usize = 4096;

pub mod __libc_single_threaded;
pub mod addmntent;
pub mod auth_hostok;
pub mod auth_timeok;
pub mod b64_ntop;
#[path = "__b64_ntop.rs"]
pub mod b64_ntop_internal;
pub mod b64_pton;
#[path = "__b64_pton.rs"]
pub mod b64_pton_internal;
pub mod backtrace;
pub mod backtrace_symbols;
pub mod backtrace_symbols_fd;
pub mod cgetcap;
pub mod cgetclose;
pub mod cgetent;
pub mod cgetfirst;
pub mod cgetmatch;
pub mod cgetnext;
pub mod cgetnum;
pub mod cgetset;
pub mod cgetstr;
pub mod cgetustr;
pub mod copy_file_range;
pub mod crypt;
pub mod crypt_r;
pub mod devname;
pub mod endmntent;
pub mod endttyent;
pub mod endusershell;
pub mod endutent;
pub mod endutxent;
#[path = "verr.rs"]
pub mod err;
pub mod expand_number;
pub mod fgetgrent;
pub mod fgetpwent;
pub mod fmt_scaled;
pub mod forkpty;
pub mod fparseln;
pub mod getbsize;
pub mod getcap_state;
pub mod getdomainname;
#[path = "_getlong.rs"]
pub mod getlong;
pub mod getmntent;
pub mod getmntent_r;
pub mod getmode;
pub mod getpeerucred;
#[path = "_getshort.rs"]
pub mod getshort;
pub mod gettid;
pub mod getttyent;
pub mod getttynam;
pub mod getusershell;
pub mod getutent;
pub mod getutent_r;
pub mod getutid;
pub mod getutid_r;
pub mod getutline;
pub mod getutline_r;
pub mod getutxent;
pub mod getutxid;
pub mod getutxline;
pub mod getutxuser;
pub mod grantpt;
pub mod hasmntopt;
pub mod humanize_number;
pub mod innetgr;
pub mod login;
pub(crate) mod login_cap_state;
pub mod login_close;
pub mod login_getcapbool;
pub mod login_getcapnum;
pub mod login_getcapstr;
pub mod login_getcaptime;
pub mod login_getclass;
pub mod login_getpwclass;
pub mod login_tty;
pub mod logout;
pub mod logwtmp;
pub mod mallinfo;
pub mod mallinfo2;
pub mod mntent_state;
pub mod mremap;
#[path = "adjtimex.rs"]
pub mod ntp_adjtime;
pub mod nvis;
#[path = "obstack_begin.rs"]
pub mod obstack;
#[cfg(target_os = "none")]
#[path = "obstack_vprintf.rs"]
pub mod obstack_printf;
pub mod openpty;
pub mod pidfile;
pub mod posix_openpt;
pub mod ptsname;
pub mod ptsname_r;
pub mod pty_state;
pub mod pututline;
pub mod pututxline;
pub mod readpassphrase;
pub mod sbrk;
pub mod scan_scaled;
pub mod sched_cpucount;
pub mod setmntent;
pub mod setmode;
pub mod setttyent;
pub mod setusershell;
pub mod setutent;
pub mod setutxdb;
pub mod setutxent;
pub mod sl_add;
pub mod sl_find;
pub mod sl_free;
pub mod sl_init;
pub mod snvis;
pub mod strnunvis;
pub mod strnunvisx;
pub mod strnvis;
pub mod strnvisx;
pub mod strsnvis;
pub mod strsnvisx;
pub mod strsvis;
pub mod strsvisx;
pub mod strunvis;
pub mod strunvisx;
pub mod strvis;
pub mod strvisx;
pub mod svis;
pub mod ttyent_state;
pub mod unlockpt;
pub mod unvis;
pub mod updwtmp;
pub mod updwtmpx;
pub mod usershell_state;
pub(crate) mod utmpx_state;
pub mod utmpxname;
pub mod uuid_compare;
pub mod uuid_create;
pub mod uuid_create_nil;
pub mod uuid_dec_be;
pub mod uuid_dec_le;
pub mod uuid_enc_be;
pub mod uuid_enc_le;
pub mod uuid_equal;
pub mod uuid_from_string;
pub mod uuid_hash;
pub mod uuid_is_nil;
pub mod uuid_to_string;
pub mod valloc;
pub mod vis;
#[path = "vwarn.rs"]
pub mod vwarn;

// P1c-ipc-tty: one module per exported symbol or alias group. The archive check K4 limits a
// member to four global text symbols, so the AIO `64` spellings share their base module and
// every other family is split one symbol per file.
pub mod __raven_va_mq_open;
pub mod __raven_va_semctl;
pub mod aio_cancel;
pub mod aio_error;
pub mod aio_fsync;
pub mod aio_read;
pub mod aio_return;
pub mod aio_suspend;
pub mod aio_write;
pub mod cfgetispeed;
pub mod cfgetospeed;
pub mod cfsetispeed;
pub mod cfsetospeed;
pub mod cfsetspeed;
pub mod fattach;
pub mod ftok;
pub mod getmsg;
pub mod isastream;
pub mod lio_listio;
pub mod mq_close;
pub mod mq_getattr;
pub mod mq_notify;
pub mod mq_receive;
pub mod mq_send;
pub mod mq_setattr;
pub mod mq_timedreceive;
pub mod mq_timedsend;
pub mod mq_unlink;
pub mod msgctl;
pub mod msgget;
pub mod msgrcv;
pub mod msgsnd;
pub mod putmsg;
pub mod semget;
pub mod semop;
pub mod semtimedop;
pub mod shm_open;
pub mod shm_unlink;
pub mod shmat;
pub mod shmctl;
pub mod shmdt;
pub mod shmget;
pub mod stropts_state;
pub mod tcdrain;
pub mod tcflow;
pub mod tcflush;
pub mod tcgetsid;
pub mod tcgetwinsize;
pub mod tcsendbreak;
pub mod tcsetwinsize;
pub mod tty_ipc_state;

/// Release every chunk and object at or above `obj`.
///
/// The K4 archive rule counts C text symbols per member; the begin/grow/alloc/finish family
/// already fills `compat/obstack.rs`, so the free entry point lives here.
///
/// # Safety
/// `obstack` is a live initialised obstack; `obj` is null or points into it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obstack_free(obstack: *mut obstack::Obstack, obj: *mut c_void) {
    // SAFETY: the caller's obstack contract.
    unsafe { obstack::free_impl(obstack, obj) }
}

/// The C `FILE` type (opaque to this shell; the stdio crate owns its layout).
pub(crate) type File = c_void;

unsafe extern "C" {
    pub(crate) fn realloc(pointer: *mut c_void, size: usize) -> *mut c_void;
    pub(crate) fn getenv(name: *const c_char) -> *mut c_char;
    pub(crate) fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    pub(crate) fn close(fd: c_int) -> c_int;
    pub(crate) fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
    pub(crate) fn write(fd: c_int, buffer: *const c_void, count: usize) -> isize;
    pub(crate) fn unlink(path: *const c_char) -> c_int;
    pub(crate) fn getpid() -> c_int;
    pub(crate) fn atexit(hook: extern "C" fn()) -> c_int;
    pub(crate) fn umask(mask: u32) -> u32;
    pub(crate) fn fopen(path: *const c_char, mode: *const c_char) -> *mut File;
    pub(crate) fn fclose(file: *mut File) -> c_int;
    pub(crate) fn fgets(buffer: *mut c_char, size: c_int, file: *mut File) -> *mut c_char;
    pub(crate) fn fgetln(file: *mut File, length: *mut usize) -> *mut c_char;
    pub(crate) fn fseek(file: *mut File, offset: i64, whence: c_int) -> c_int;
    pub(crate) fn fwrite(
        buffer: *const c_void,
        size: usize,
        count: usize,
        file: *mut File,
    ) -> usize;
    pub(crate) fn tcgetattr(
        fd: c_int,
        termios: *mut raven_libc_abi::generated::structs::Termios,
    ) -> c_int;
    pub(crate) fn tcsetattr(
        fd: c_int,
        actions: c_int,
        termios: *const raven_libc_abi::generated::structs::Termios,
    ) -> c_int;
    pub(crate) fn ioctl(fd: c_int, request: core::ffi::c_ulong, ...) -> c_int;
    pub(crate) fn setsid() -> c_int;
    pub(crate) fn dup2(from: c_int, to: c_int) -> c_int;
    pub(crate) fn fork() -> c_int;
    pub(crate) fn signal(signum: c_int, handler: usize) -> usize;
    pub(crate) fn raise(signum: c_int) -> c_int;
}

pub(crate) use grantpt::grantpt;
pub(crate) use posix_openpt::posix_openpt;
pub(crate) use ptsname_r::ptsname_r;
pub(crate) use unlockpt::unlockpt;

/// `TCSAFLUSH`.
pub(crate) const TCSAFLUSH: c_int = 2;
/// `O_RDWR`.
pub(crate) const O_RDWR: c_int = 2;
/// `O_NOCTTY`.
pub(crate) const O_NOCTTY: c_int = 0o400;
/// `TIOCSCTTY`.
pub(crate) const TIOCSCTTY: core::ffi::c_ulong = 0x2000_7461;
/// `TIOCSWINSZ`.
pub(crate) const TIOCSWINSZ: core::ffi::c_ulong = 0x8008_7467;
/// `SEEK_END`.
pub(crate) const SEEK_END: c_int = 2;

#[cfg(test)]
#[path = "mod_ut.rs"]
mod tests;

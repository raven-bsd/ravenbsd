// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `strerrorname_np(3)`: the symbolic name of an errno value.
//!
//! The names are the Raven ABI errno table (`raven-libc-abi` generated from
//! `abi/errno.toml`, itself derived from FreeBSD `sys/sys/errno.h`); the GNU
//! `_np` contract returns the macro name without a prefix, `"0"` for zero and
//! NULL for a value the table does not know.

use core::ffi::{c_char, c_int};
use core::ptr;

/// The symbolic errno name, or NULL.
#[unsafe(no_mangle)]
pub extern "C" fn strerrorname_np(errnum: c_int) -> *const c_char {
    let name: &[u8] = match errnum {
        1 => b"EPERM\0".as_slice(),
        2 => b"ENOENT\0".as_slice(),
        3 => b"ESRCH\0".as_slice(),
        4 => b"EINTR\0".as_slice(),
        5 => b"EIO\0".as_slice(),
        6 => b"ENXIO\0".as_slice(),
        7 => b"E2BIG\0".as_slice(),
        8 => b"ENOEXEC\0".as_slice(),
        9 => b"EBADF\0".as_slice(),
        10 => b"ECHILD\0".as_slice(),
        11 => b"EDEADLK\0".as_slice(),
        12 => b"ENOMEM\0".as_slice(),
        13 => b"EACCES\0".as_slice(),
        14 => b"EFAULT\0".as_slice(),
        15 => b"ENOTBLK\0".as_slice(),
        16 => b"EBUSY\0".as_slice(),
        17 => b"EEXIST\0".as_slice(),
        18 => b"EXDEV\0".as_slice(),
        19 => b"ENODEV\0".as_slice(),
        20 => b"ENOTDIR\0".as_slice(),
        21 => b"EISDIR\0".as_slice(),
        22 => b"EINVAL\0".as_slice(),
        23 => b"ENFILE\0".as_slice(),
        24 => b"EMFILE\0".as_slice(),
        25 => b"ENOTTY\0".as_slice(),
        26 => b"ETXTBSY\0".as_slice(),
        27 => b"EFBIG\0".as_slice(),
        28 => b"ENOSPC\0".as_slice(),
        29 => b"ESPIPE\0".as_slice(),
        30 => b"EROFS\0".as_slice(),
        31 => b"EMLINK\0".as_slice(),
        32 => b"EPIPE\0".as_slice(),
        33 => b"EDOM\0".as_slice(),
        34 => b"ERANGE\0".as_slice(),
        35 => b"EAGAIN\0".as_slice(),
        36 => b"EINPROGRESS\0".as_slice(),
        37 => b"EALREADY\0".as_slice(),
        38 => b"ENOTSOCK\0".as_slice(),
        39 => b"EDESTADDRREQ\0".as_slice(),
        40 => b"EMSGSIZE\0".as_slice(),
        41 => b"EPROTOTYPE\0".as_slice(),
        42 => b"ENOPROTOOPT\0".as_slice(),
        43 => b"EPROTONOSUPPORT\0".as_slice(),
        44 => b"ESOCKTNOSUPPORT\0".as_slice(),
        45 => b"ENOTSUP\0".as_slice(),
        46 => b"EPFNOSUPPORT\0".as_slice(),
        47 => b"EAFNOSUPPORT\0".as_slice(),
        48 => b"EADDRINUSE\0".as_slice(),
        49 => b"EADDRNOTAVAIL\0".as_slice(),
        50 => b"ENETDOWN\0".as_slice(),
        51 => b"ENETUNREACH\0".as_slice(),
        52 => b"ENETRESET\0".as_slice(),
        53 => b"ECONNABORTED\0".as_slice(),
        54 => b"ECONNRESET\0".as_slice(),
        55 => b"ENOBUFS\0".as_slice(),
        56 => b"EISCONN\0".as_slice(),
        57 => b"ENOTCONN\0".as_slice(),
        58 => b"ESHUTDOWN\0".as_slice(),
        59 => b"ETOOMANYREFS\0".as_slice(),
        60 => b"ETIMEDOUT\0".as_slice(),
        61 => b"ECONNREFUSED\0".as_slice(),
        62 => b"ELOOP\0".as_slice(),
        63 => b"ENAMETOOLONG\0".as_slice(),
        64 => b"EHOSTDOWN\0".as_slice(),
        65 => b"EHOSTUNREACH\0".as_slice(),
        66 => b"ENOTEMPTY\0".as_slice(),
        67 => b"EPROCLIM\0".as_slice(),
        68 => b"EUSERS\0".as_slice(),
        69 => b"EDQUOT\0".as_slice(),
        70 => b"ESTALE\0".as_slice(),
        71 => b"EREMOTE\0".as_slice(),
        72 => b"EBADRPC\0".as_slice(),
        73 => b"ERPCMISMATCH\0".as_slice(),
        74 => b"EPROGUNAVAIL\0".as_slice(),
        75 => b"EPROGMISMATCH\0".as_slice(),
        76 => b"EPROCUNAVAIL\0".as_slice(),
        77 => b"ENOLCK\0".as_slice(),
        78 => b"ENOSYS\0".as_slice(),
        79 => b"EFTYPE\0".as_slice(),
        80 => b"EAUTH\0".as_slice(),
        81 => b"ENEEDAUTH\0".as_slice(),
        82 => b"EIDRM\0".as_slice(),
        83 => b"ENOMSG\0".as_slice(),
        84 => b"EOVERFLOW\0".as_slice(),
        85 => b"ECANCELED\0".as_slice(),
        86 => b"EILSEQ\0".as_slice(),
        87 => b"ENOATTR\0".as_slice(),
        88 => b"EDOOFUS\0".as_slice(),
        89 => b"EBADMSG\0".as_slice(),
        90 => b"EMULTIHOP\0".as_slice(),
        91 => b"ENOLINK\0".as_slice(),
        92 => b"EPROTO\0".as_slice(),
        93 => b"ENOTCAPABLE\0".as_slice(),
        94 => b"ECAPMODE\0".as_slice(),
        95 => b"ENOTRECOVERABLE\0".as_slice(),
        96 => b"EOWNERDEAD\0".as_slice(),
        97 => b"EINTEGRITY\0".as_slice(),
        0 => b"0\0".as_slice(),
        _ => return ptr::null(),
    };
    name.as_ptr().cast()
}

#[cfg(test)]
#[path = "strerrorname_np_ut.rs"]
mod tests;

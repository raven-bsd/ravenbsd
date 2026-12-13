// SPDX-License-Identifier: MIT
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `setpgrp(3)`: the POSIX/XSI no-argument form, `setpgid(0, 0)`.
// RavenBSD: transpiled from musl:src/unistd/setpgrp.c @ 7813e9119eb5fe681b6750b8a033a0490bca0941
//!
//! Transpiled from musl `src/unistd/setpgrp.c` @
//! `7813e9119eb5fe681b6750b8a033a0490bca0941`; the header contract is the
//! musl-derived `pid_t setpgrp(void)` already declared in `unistd.h`.
//! Permission is hereby granted to use, copy, modify and distribute this
//! software for any purpose with or without fee.

use core::ffi::c_int;

/// `setpgrp`: put the calling process in a new process group.
#[unsafe(no_mangle)]
pub extern "C" fn setpgrp() -> c_int {
    crate::process::setpgid::setpgid(0, 0)
}

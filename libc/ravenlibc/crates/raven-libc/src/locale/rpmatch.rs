// SPDX-License-Identifier: BSD-2-Clause
// Copyright (c) 2004-2005 Tim J. Robbins.
// All rights reserved.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: transpiled from freebsd:lib/libc/locale/rpmatch.c @
// 133344405f532bd54ff3629a77d4c4e062f01fdb
// (file revision tag: $FreeBSD: lib/libc/locale/rpmatch.c,v 1.2 2005/07/24 16:00:00 tjr Exp $)
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions
// are met:
// 1. Redistributions of source code must retain the above copyright
//    notice, this list of conditions and the following disclaimer.
// 2. Redistributions in binary form must reproduce the above copyright
//    notice, this list of conditions and the following disclaimer in the
//    documentation and/or other materials provided with the distribution.
//
// THIS SOFTWARE IS PROVIDED BY THE AUTHOR AND CONTRIBUTORS ``AS IS'' AND
// ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
// ARE DISCLAIMED.  IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS BE LIABLE
// FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
// DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
// OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
// HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
// LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
// OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
// SUCH DAMAGE.

//! `rpmatch` from `<stdlib.h>`.
//!
//! The donor compiles the active `LC_MESSAGES` `YESEXPR` and `NOEXPR` regular
//! expressions as POSIX extended expressions and matches the response against
//! them. The first hit wins: a yes expression match returns 1, a no expression
//! match returns 0, anything else (or a compile failure) returns -1.

use core::ffi::{c_char, c_int};

use raven_libc_locale::langinfo::{NOEXPR, YESEXPR, nl_langinfo};
use raven_libc_regex::consts::{REG_EXTENDED, REG_NOSUB};
use raven_libc_regex::{RegMatch, Regex, regcomp, regexec};

use super::{current_locale, current_table};
use crate::regex::ShellLocale;

/// The donor's `regcomp` flag pair for both expressions.
const FLAGS: u32 = REG_EXTENDED | REG_NOSUB;

/// Strip the terminator `nl_langinfo` keeps, yielding the donor's C string body.
fn pattern(text: &[u8]) -> &[u8] {
    text.strip_suffix(&[0]).unwrap_or(text)
}

fn compile(text: &[u8]) -> Option<Regex> {
    regcomp(pattern(text), FLAGS, &ShellLocale).ok()
}

fn matched(re: &Regex, response: &[u8]) -> bool {
    let mut none: [RegMatch; 0] = [];
    regexec(re, response, &mut none, 0, &ShellLocale).is_ok()
}

/// The donor's body without the C pointer: 1 yes, 0 no, -1 neither or error.
pub(crate) fn rpmatch_bytes(response: &[u8]) -> c_int {
    let locale = current_locale();
    let table = current_table();
    // The donor regfrees `yes` before returning -1 when the no expression fails to compile;
    // both values are owned here, so returning early drops `yes` exactly once.
    let Some(yes) = compile(nl_langinfo(YESEXPR, &locale, table)) else {
        return -1;
    };
    let Some(no) = compile(nl_langinfo(NOEXPR, &locale, table)) else {
        return -1;
    };
    if matched(&yes, response) {
        1
    } else if matched(&no, response) {
        0
    } else {
        -1
    }
}

/// `rpmatch`.
///
/// # Safety
/// `response` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rpmatch(response: *const c_char) -> c_int {
    // SAFETY: the caller's C string contract; NULL reads as the empty response.
    let bytes = unsafe { crate::ffi::cstr::slice(response) };
    rpmatch_bytes(bytes)
}

#[cfg(test)]
#[path = "rpmatch_ut.rs"]
mod tests;

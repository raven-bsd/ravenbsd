// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2000 The NetBSD Foundation, Inc.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `fmtcheck`: format-string compatibility check.
//!
//! Literal transpilation of FreeBSD `lib/libc/gen/fmtcheck.c` @
//! 133344405f532bd54ff3629a77d4c4e062f01fdb (BSD-2-Clause), itself the
//! NetBSD `lib/libc/gen/fmtcheck.c` function.  The state machine, the enum
//! order, the width/precision/modifier parsing and the `f2` fallbacks are the
//! donor's; only the C pointer walking is expressed as byte indices.  The
//! donor is BSD-2-Clause; this derived file carries the repository's
//! BSD-3-Clause terms and reproduces the donor notice below.

use core::ffi::c_char;

/// The donor's `enum __e_fmtcheck_types`, in donor order.
#[allow(dead_code)] // `Short` is present in the donor enum but never returned.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Eft {
    Start,
    Short,
    Int,
    WintT,
    Long,
    Quad,
    IntmaxT,
    PtrdiffT,
    SizeT,
    CharPointer,
    ShortPointer,
    IntPointer,
    LongPointer,
    QuadPointer,
    IntmaxTPointer,
    PtrdiffTPointer,
    SizeTPointer,
    Double,
    LongDouble,
    String,
    WString,
    Width,
    Precision,
    Done,
    Unknown,
}

/// The donor's `enum e_modifier`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Modifier {
    None,
    Char,
    Short,
    Long,
    Quad,
    IntmaxT,
    LongDouble,
    PtrdiffT,
    SizeT,
}

/// The byte at `index`, or NUL past the end (the donor never reads there).
fn byte(bytes: &[u8], index: usize) -> u8 {
    bytes.get(index).copied().unwrap_or(0)
}

/// `get_next_format_from_precision`.
fn next_from_precision(bytes: &[u8], mut f: usize) -> (usize, Eft) {
    let mut modifier = Modifier::None;
    match byte(bytes, f) {
        b'h' => {
            f = f.saturating_add(1);
            if byte(bytes, f) == 0 {
                return (f, Eft::Unknown);
            }
            if byte(bytes, f) == b'h' {
                f = f.saturating_add(1);
                modifier = Modifier::Char;
            } else {
                modifier = Modifier::Short;
            }
        }
        b'j' => {
            f = f.saturating_add(1);
            modifier = Modifier::IntmaxT;
        }
        b'l' => {
            f = f.saturating_add(1);
            if byte(bytes, f) == 0 {
                return (f, Eft::Unknown);
            }
            if byte(bytes, f) == b'l' {
                f = f.saturating_add(1);
                modifier = Modifier::Quad;
            } else {
                modifier = Modifier::Long;
            }
        }
        b'q' => {
            f = f.saturating_add(1);
            modifier = Modifier::Quad;
        }
        b't' => {
            f = f.saturating_add(1);
            modifier = Modifier::PtrdiffT;
        }
        b'z' => {
            f = f.saturating_add(1);
            modifier = Modifier::SizeT;
        }
        b'L' => {
            f = f.saturating_add(1);
            modifier = Modifier::LongDouble;
        }
        _ => {}
    }
    if byte(bytes, f) == 0 {
        return (f, Eft::Unknown);
    }
    let conversion = byte(bytes, f);
    if b"diouxX".contains(&conversion) {
        let kind = match modifier {
            Modifier::Long => Eft::Long,
            Modifier::Quad => Eft::Quad,
            Modifier::IntmaxT => Eft::IntmaxT,
            Modifier::PtrdiffT => Eft::PtrdiffT,
            Modifier::SizeT => Eft::SizeT,
            Modifier::Char | Modifier::Short | Modifier::None => Eft::Int,
            Modifier::LongDouble => Eft::Unknown,
        };
        return (f, kind);
    }
    if conversion == b'n' {
        let kind = match modifier {
            Modifier::Char => Eft::CharPointer,
            Modifier::Short => Eft::ShortPointer,
            Modifier::Long => Eft::LongPointer,
            Modifier::Quad => Eft::QuadPointer,
            Modifier::IntmaxT => Eft::IntmaxTPointer,
            Modifier::PtrdiffT => Eft::PtrdiffTPointer,
            Modifier::SizeT => Eft::SizeTPointer,
            Modifier::None => Eft::IntPointer,
            Modifier::LongDouble => Eft::Unknown,
        };
        return (f, kind);
    }
    if b"DOU".contains(&conversion) {
        if modifier != Modifier::None {
            return (f, Eft::Unknown);
        }
        return (f, Eft::Long);
    }
    if b"aAeEfFgG".contains(&conversion) {
        let kind = match modifier {
            Modifier::LongDouble => Eft::LongDouble,
            Modifier::Long | Modifier::None => Eft::Double,
            _ => Eft::Unknown,
        };
        return (f, kind);
    }
    if conversion == b'c' {
        let kind = match modifier {
            Modifier::Long => Eft::WintT,
            Modifier::None => Eft::Int,
            _ => Eft::Unknown,
        };
        return (f, kind);
    }
    if conversion == b'C' {
        if modifier != Modifier::None {
            return (f, Eft::Unknown);
        }
        return (f, Eft::WintT);
    }
    if conversion == b's' {
        let kind = match modifier {
            Modifier::Long => Eft::WString,
            Modifier::None => Eft::String,
            _ => Eft::Unknown,
        };
        return (f, kind);
    }
    if conversion == b'S' {
        if modifier != Modifier::None {
            return (f, Eft::Unknown);
        }
        return (f, Eft::WString);
    }
    if conversion == b'p' {
        if modifier != Modifier::None {
            return (f, Eft::Unknown);
        }
        return (f, Eft::Long);
    }
    (f, Eft::Unknown)
}

/// `get_next_format_from_width`.
fn next_from_width(bytes: &[u8], mut f: usize) -> (usize, Eft) {
    if byte(bytes, f) == b'.' {
        f = f.saturating_add(1);
        if byte(bytes, f) == b'*' {
            return (f, Eft::Precision);
        }
        while byte(bytes, f).is_ascii_digit() {
            f = f.saturating_add(1);
        }
        if byte(bytes, f) == 0 {
            return (f, Eft::Unknown);
        }
    }
    next_from_precision(bytes, f)
}

/// `get_next_format`.
fn next_format(bytes: &[u8], mut f: usize, eft: Eft) -> (usize, Eft) {
    if eft == Eft::Width {
        f = f.saturating_add(1);
        return next_from_width(bytes, f);
    }
    if eft == Eft::Precision {
        f = f.saturating_add(1);
        return next_from_precision(bytes, f);
    }

    loop {
        // The donor's `strchr(f, '%')`.
        while byte(bytes, f) != 0 && byte(bytes, f) != b'%' {
            f = f.saturating_add(1);
        }
        if byte(bytes, f) == 0 {
            return (f, Eft::Done);
        }
        f = f.saturating_add(1);
        if byte(bytes, f) == 0 {
            return (f, Eft::Unknown);
        }
        if byte(bytes, f) != b'%' {
            break;
        }
        f = f.saturating_add(1);
    }

    // Eat any of the flags.
    while matches!(byte(bytes, f), b'#' | b'\'' | b'0' | b'-' | b' ' | b'+') {
        f = f.saturating_add(1);
    }

    if byte(bytes, f) == b'*' {
        return (f, Eft::Width);
    }
    while byte(bytes, f).is_ascii_digit() {
        f = f.saturating_add(1);
    }
    if byte(bytes, f) == 0 {
        return (f, Eft::Unknown);
    }
    next_from_width(bytes, f)
}

/// `__fmtcheck`: return `f1` when the two format strings agree, otherwise
/// `f2`.  A NULL `f1` returns `f2`; a NULL `f2` also returns `f2` (the donor
/// dereferences it, so this port stops before undefined behaviour).
///
/// # Safety
/// Both non-NULL pointers are NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __fmtcheck(f1: *const c_char, f2: *const c_char) -> *const c_char {
    if f1.is_null() || f2.is_null() {
        return f2;
    }
    // SAFETY: the caller grants NUL-terminated strings.
    let s1 = unsafe { core::ffi::CStr::from_ptr(f1) }.to_bytes_with_nul();
    // SAFETY: the caller grants NUL-terminated strings.
    let s2 = unsafe { core::ffi::CStr::from_ptr(f2) }.to_bytes_with_nul();

    let mut p1 = 0usize;
    let mut p2 = 0usize;
    let mut f1t = Eft::Start;
    let mut f2t = Eft::Start;
    loop {
        let (next1, kind1) = next_format(s1, p1, f1t);
        p1 = next1;
        f1t = kind1;
        if f1t == Eft::Done {
            return f1;
        }
        if f1t == Eft::Unknown {
            return f2;
        }
        let (next2, kind2) = next_format(s2, p2, f2t);
        p2 = next2;
        f2t = kind2;
        if f1t != f2t {
            return f2;
        }
    }
}

/// `fmtcheck`: return `f1` when the two format strings agree, otherwise `f2`.
///
/// The public BSD alias of `__fmtcheck`; both are aliases of one function, so R-1 keeps them
/// in the one source file.
///
/// # Safety
/// Both non-NULL pointers are NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fmtcheck(f1: *const c_char, f2: *const c_char) -> *const c_char {
    // SAFETY: the same pointer contract as `__fmtcheck`.
    unsafe { __fmtcheck(f1, f2) }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::undocumented_unsafe_blocks
)]
#[path = "fmtcheck_ut.rs"]
mod tests;

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Shell errno tests: the native compatibility path reports the canonical ABI values.

use super::*;

/// The compat shell must not carry its own errno numbers: every value comes from the generated
/// ABI table, so a native wrapper can never report another personality's number. A locally
/// defined `E...: c_int` is exactly the drift the audit found (ENOSYS 38 / ENAMETOOLONG 36).
#[test]
fn compat_wrappers_use_generated_native_constants() {
    let raw = include_str!("mod.rs").lines().find_map(|line| {
        let trimmed = line.trim();
        let declaration = trimmed
            .strip_prefix("pub(crate) const ")
            .or_else(|| trimmed.strip_prefix("const "));
        match declaration {
            Some(rest) if rest.starts_with('E') && rest.contains(": c_int") => Some(trimmed),
            _ => None,
        }
    });
    assert!(
        raw.is_none(),
        "raw numeric errno definition in the native compat path: {raw:?}"
    );
    // Positive control: the same shell still reports its documented errno.
    let _guard = crate::ffi::TestLock::acquire();
    crate::ffi::errno::set_raw(0);
    // SAFETY: `posix_openpt` takes the flags scalar only; access bits 3 are rejected before any
    // scheme call.
    assert_eq!(unsafe { posix_openpt(3) }, -1);
    assert_eq!(crate::ffi::errno::get(), raven_libc_abi::errno::EINVAL);
}

/// The unimplemented-pty error helper must publish the native ENOSYS (78), not the Linux number
/// 38 that the native ABI assigns to ENOTSOCK.
#[test]
fn unimplemented_pty_returns_native_enosys() {
    let _guard = crate::ffi::TestLock::acquire();
    crate::ffi::errno::set_raw(0);
    assert_eq!(unsupported(), -1);
    assert_eq!(crate::ffi::errno::get(), 78, "native ENOSYS is 78");
    assert_ne!(crate::ffi::errno::get(), 38, "38 is native ENOTSOCK");
}

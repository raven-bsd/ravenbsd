// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `warn(3)` targets: the `v*` back ends for the variadic `warn*` trampolines.
//!
//! Split from `compat/err.rs` so each export file stays within the one-symbol budget.

/// `vwarn`: print `progname: format: strerror(errno)` and keep `errno`.
#[cfg(target_os = "none")]
mod warn_with_errno {
    use crate::compat::err::emit;
    use crate::stdio::va::List;
    use core::ffi::c_char;

    crate::raven_variadic!(prefix: "", export: "warn", target: vwarn, named: 1);

    /// # Safety
    /// `format` is NULL or NUL terminated; `list` was built by the `warn` trampoline.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn vwarn(format: *const c_char, list: *mut List) {
        let saved = crate::ffi::errno::get();
        // SAFETY: forwarded caller/trampoline contract.
        unsafe { emit(format, list, Some(saved), None) };
        crate::ffi::errno::set_raw(saved);
    }
}

/// `vwarnx`: print `progname: format` and keep `errno`.
#[cfg(target_os = "none")]
mod vwarnx {
    use crate::compat::err::emit;
    use crate::stdio::va::List;
    use core::ffi::c_char;

    crate::raven_variadic!(prefix: "", export: "warnx", target: vwarnx, named: 1);

    /// # Safety
    /// `format` is NULL or NUL terminated; `list` was built by the `warnx` trampoline.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn vwarnx(format: *const c_char, list: *mut List) {
        let saved = crate::ffi::errno::get();
        // SAFETY: forwarded caller/trampoline contract.
        unsafe { emit(format, list, None, None) };
        crate::ffi::errno::set_raw(saved);
    }
}

/// `vwarnc`: print `progname: format: strerror(code)` and keep `errno`.
#[cfg(target_os = "none")]
mod vwarnc {
    use crate::compat::err::emit;
    use crate::stdio::va::List;
    use core::ffi::{c_char, c_int};

    crate::raven_variadic!(prefix: "", export: "warnc", target: vwarnc, named: 2);

    /// # Safety
    /// `format` is NULL or NUL terminated; `list` was built by the `warnc` trampoline.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn vwarnc(code: c_int, format: *const c_char, list: *mut List) {
        let saved = crate::ffi::errno::get();
        // SAFETY: forwarded caller/trampoline contract.
        unsafe { emit(format, list, Some(code), None) };
        crate::ffi::errno::set_raw(saved);
    }
}

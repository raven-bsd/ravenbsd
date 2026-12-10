// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Host-side ABI check of the public `strtod_l` return convention.
//!
//! The `stdlib` module that owns `strtod_l.rs` is target-only, so this row is hosted from the
//! `va` tests, next to the other AArch64 public C-boundary rows. It cross-compiles the real
//! `src/stdlib/strtod_l.rs` for the packed target and disassembles the exported symbol: a
//! hard-float C caller reads the `double` result from `d0`, while the soft-float Rust artifact
//! produces it in `x0`.

use super::aarch64_fp_abi;

#[path = "strtod_l.rs"]
mod implementation;

/// The synthetic installed numeric category with a comma decimal point.
fn comma_numeric(name: &[u8], file: &[u8]) -> Option<Vec<u8>> {
    if name == b"zz_ZZ" && file == b"LC_NUMERIC" {
        Some(b"# RavLocale 1 LC_NUMERIC zz_ZZ\n,\n.\n3\n# EOF\n".to_vec())
    } else {
        None
    }
}

#[test]
fn strtod_l_uses_the_requested_locale() {
    use core::ffi::{c_char, c_int};

    use raven_libc_abi::misc::LC_NUMERIC_MASK;

    let _guard = crate::ffi::TestLock::acquire();
    // SAFETY: the provider returns the synthetic installed LC_NUMERIC category.
    unsafe { crate::locale::install_data_provider(comma_numeric) };
    // SAFETY: the name is NUL terminated; a NULL base starts from the C locale.
    let object = unsafe {
        crate::locale::newlocale_impl(
            LC_NUMERIC_MASK as c_int,
            b"zz_ZZ\0".as_ptr().cast::<c_char>(),
            core::ptr::null_mut(),
        )
    };
    assert!(!object.is_null(), "newlocale(zz_ZZ) failed");
    let mut end: *mut c_char = core::ptr::null_mut();
    // SAFETY: `object` is a live locale; the input is NUL terminated.
    let value =
        unsafe { implementation::strtod_l_body(b"1,5x\0".as_ptr().cast(), &mut end, object) };
    assert_eq!(value, 1.5, "strtod_l ignored the requested decimal point");
    // SAFETY: the end pointer is inside the input buffer.
    assert_eq!(unsafe { crate::ffi::cstr::slice(end) }, b"x");
    // SAFETY: `object` is live and no longer needed.
    unsafe { crate::locale::freelocale_impl(object) };
}

#[test]
fn strtod_l_returns_in_d0_abi() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let source_path = manifest.join("src/stdlib/strtod_l.rs");
    let source = format!(
        "#![no_std]\n\
         mod stdlib {{\n\
         \x20   pub mod atof {{\n\
         \x20       use core::ffi::{{c_char, c_double}};\n\
         \x20       #[allow(dead_code)]\n\
         \x20       pub unsafe extern \"C\" fn strtod_c(\n\
         \x20           _s: *const c_char,\n\
         \x20           _endptr: *mut *mut c_char,\n\
         \x20       ) -> c_double {{ 0.0 }}\n\
         \x20   }}\n\
         \x20   #[path = \"{}\"]\n\
         \x20   pub mod strtod_l;\n\
         }}\n",
        source_path.display()
    );
    let object = aarch64_fp_abi::compile(&source, "strtod-l-abi", &[]);
    let text = aarch64_fp_abi::disassemble(&object);
    let start = text
        .find("<strtod_l>:")
        .unwrap_or_else(|| panic!("public export missing:\n{text}"));
    let shim = &text[start..];
    let shim = &shim[..shim.find("\n\n").unwrap_or(shim.len())];
    let flat = aarch64_fp_abi::flat(shim);
    assert!(
        flat.contains("fmov d0, x0"),
        "strtod_l must return f64 in d0, not the soft-float x0:\n{text}"
    );
    // The shim calls the body, so it must preserve the caller's link register across that call
    // and return to the C caller instead of looping on its own `bl` target.
    let bl = flat
        .find("bl ")
        .unwrap_or_else(|| panic!("body call missing:\n{text}"));
    let save = flat
        .find("str x30, [sp,")
        .unwrap_or_else(|| panic!("link register not saved:\n{text}"));
    let restore = flat
        .find("ldr x30, [sp,")
        .unwrap_or_else(|| panic!("link register not restored:\n{text}"));
    assert!(
        save < bl && bl < restore && flat[restore..].contains("ret"),
        "the shim must save and restore x30 around the body call:\n{text}"
    );
}

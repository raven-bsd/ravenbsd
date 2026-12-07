// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `__b64_pton` alias test.

use super::*;

#[test]
fn the_internal_name_decodes_like_the_public_one() {
    let mut public = [0u8; 32];
    let mut internal = [0u8; 32];
    // SAFETY: both buffers are 32 writable bytes.
    unsafe {
        let first =
            crate::compat::b64_pton::b64_pton(c"YWJj".as_ptr(), public.as_mut_ptr(), public.len());
        let second = __b64_pton(c"YWJj".as_ptr(), internal.as_mut_ptr(), internal.len());
        assert_eq!(first, second);
    }
    assert_eq!(public, internal);
}

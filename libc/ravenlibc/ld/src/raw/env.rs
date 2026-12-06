// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
//! The raw start-stack environment reader.

/// The maximum number of environment entries scanned at start-up.
pub const MAX_ENV_ENTRIES: usize = 4096;
/// The maximum length of one environment string scanned at start-up.
pub const MAX_ENV_STRING: usize = 4096;

/// Find `<name>=<value>` in a NUL-terminated environment pointer array.
///
/// # Safety
///
/// `envp` must point at a NUL-terminated array of NUL-terminated strings that stays readable
/// for `'a`. At most [`MAX_ENV_ENTRIES`] entries and [`MAX_ENV_STRING`] bytes of each entry
/// are read.
#[allow(unsafe_code)]
pub unsafe fn env_value<'a>(envp: *const *const u8, name: &[u8]) -> Option<&'a [u8]> {
    if envp.is_null() || name.is_empty() {
        return None;
    }
    for index in 0..MAX_ENV_ENTRIES {
        // SAFETY: the caller guarantees a NUL-terminated pointer array.
        let entry = unsafe { *envp.add(index) };
        if entry.is_null() {
            return None;
        }
        let mut length = 0usize;
        while length < MAX_ENV_STRING {
            // SAFETY: the caller guarantees NUL-terminated strings.
            if unsafe { *entry.add(length) } == 0 {
                break;
            }
            length = length.saturating_add(1);
        }
        if length == MAX_ENV_STRING {
            continue;
        }
        // SAFETY: `length` was just measured inside the string.
        let text = unsafe { core::slice::from_raw_parts(entry, length) };
        if let Some(rest) = text.strip_prefix(name)
            && let Some(value) = rest.strip_prefix(b"=")
        {
            return Some(value);
        }
    }
    None
}

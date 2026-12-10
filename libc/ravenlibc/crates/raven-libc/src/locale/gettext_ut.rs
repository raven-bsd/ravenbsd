// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::undocumented_unsafe_blocks
)]

//! LC-47: gettext shared-state synchronization and result lifetime.

use super::*;
use crate::ffi::TestLock;
use alloc::collections::BTreeMap;
use raven_libc_locale::gettext::FileSource;
use raven_libc_locale::locale::{EnvSource, LC_MESSAGES, LocaleState, LocaleValidator};
use std::sync::{Arc, Barrier};

struct Installed;
impl LocaleValidator for Installed {
    fn available(&self, _category: usize, name: &[u8]) -> bool {
        name == b"en_US.UTF-8"
    }
}

struct Empty;
impl EnvSource for Empty {
    fn get(&self, _name: &[u8]) -> Option<&[u8]> {
        None
    }
}

struct Fs(BTreeMap<Vec<u8>, Vec<u8>>);
impl FileSource for Fs {
    fn read_all(&self, path: &[u8], max: usize) -> Option<Vec<u8>> {
        self.0.get(path).filter(|data| data.len() <= max).cloned()
    }
}

fn mo(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
    let n = entries.len();
    let orig = 20usize;
    let trans = orig + 8 * n;
    let strings = trans + 8 * n;
    let mut data = vec![0u8; strings];
    let put = |data: &mut Vec<u8>, at: usize, value: u32| {
        if let Some(slot) = data.get_mut(at..at + 4) {
            slot.copy_from_slice(&value.to_le_bytes());
        }
    };
    put(&mut data, 0, 0x9504_12de);
    put(&mut data, 8, n as u32);
    put(&mut data, 12, orig as u32);
    put(&mut data, 16, trans as u32);
    for (index, (key, value)) in entries.iter().enumerate() {
        let key_at = data.len();
        data.extend_from_slice(key);
        data.push(0);
        let value_at = data.len();
        data.extend_from_slice(value);
        data.push(0);
        put(&mut data, orig + index * 8, key.len() as u32);
        put(&mut data, orig + index * 8 + 4, key_at as u32);
        put(&mut data, trans + index * 8, value.len() as u32);
        put(&mut data, trans + index * 8 + 4, value_at as u32);
    }
    data
}

fn locale() -> LocaleState {
    let mut state = LocaleState::new();
    let _ = state.setlocale_checked(LC_MESSAGES, Some(b"en_US.UTF-8"), &Empty, &Installed);
    state
}

fn catalog(dir: &[u8], domain: &[u8], translation: &[u8]) -> Fs {
    let mut path = Vec::new();
    path.extend_from_slice(dir);
    path.push(b'/');
    path.extend_from_slice(b"en_US.UTF-8/LC_MESSAGES/");
    path.extend_from_slice(domain);
    path.extend_from_slice(b".mo");
    let mut files = BTreeMap::new();
    files.insert(path, mo(&[(b"", b""), (b"key", translation)]));
    Fs(files)
}

fn bytes_at(pointer: *const u8, length: usize) -> &'static [u8] {
    // SAFETY: the test only reads a result the contract says stays live across the other
    // ordinary lookups it performs in between.
    unsafe { core::slice::from_raw_parts(pointer, length) }
}

#[test]
fn concurrent_gettext_results_are_stable() {
    let _guard = TestLock::acquire();
    const FIRST: &[u8] = b"catalog-a-translation";
    const SECOND: &[u8] = b"b";
    let translated = Arc::new(Barrier::new(2));
    let reused = Arc::new(Barrier::new(2));

    let first_translated = translated.clone();
    let first_reused = reused.clone();
    let first = std::thread::spawn(move || {
        let state = locale();
        let files = catalog(b"/usr/share/locale", b"catalog-a", FIRST);
        let (pointer, length) = {
            let mut gettext = gettext_state();
            let result = gettext.dcngettext(
                &files,
                &Empty,
                Some(b"catalog-a"),
                b"key",
                b"key",
                1,
                LC_MESSAGES,
                &state.global(),
                state.table(),
            );
            assert_eq!(result, FIRST, "catalog A did not translate");
            (result.as_ptr(), result.len())
        };
        first_translated.wait();
        first_reused.wait();
        assert_eq!(
            bytes_at(pointer, length),
            FIRST,
            "an ordinary lookup in another thread changed catalog A's result"
        );
        assert_eq!(
            // SAFETY: the catalog slice is NUL terminated in the retained `.mo` image.
            unsafe { *pointer.add(length) },
            0,
            "catalog A's result is not a C string"
        );
        for _ in 0..100 {
            let mut gettext = gettext_state();
            let result = gettext.dcngettext(
                &files,
                &Empty,
                Some(b"catalog-a"),
                b"key",
                b"key",
                1,
                LC_MESSAGES,
                &state.global(),
                state.table(),
            );
            assert_eq!(result, FIRST, "concurrent catalog A lookup lost its text");
        }
    });

    let second_translated = translated.clone();
    let second_reused = reused.clone();
    let second = std::thread::spawn(move || {
        let state = locale();
        let files = catalog(b"/usr/share/locale", b"catalog-b", SECOND);
        second_translated.wait();
        {
            let mut gettext = gettext_state();
            let result = gettext.dcngettext(
                &files,
                &Empty,
                Some(b"catalog-b"),
                b"key",
                b"key",
                1,
                LC_MESSAGES,
                &state.global(),
                state.table(),
            );
            assert_eq!(result, SECOND, "catalog B did not translate");
        }
        second_reused.wait();
        for _ in 0..100 {
            let mut gettext = gettext_state();
            let result = gettext.dcngettext(
                &files,
                &Empty,
                Some(b"catalog-b"),
                b"key",
                b"key",
                1,
                LC_MESSAGES,
                &state.global(),
                state.table(),
            );
            assert_eq!(result, SECOND, "concurrent catalog B lookup lost its text");
        }
    });

    first.join().expect("catalog A thread");
    second.join().expect("catalog B thread");
}

#[test]
fn fallback_gettext_result_survives_other_lookups() {
    let _guard = TestLock::acquire();
    let first = b"fallback-first-message\0";
    let second = b"x\0";
    let result = unsafe { gettext_impl(first.as_ptr().cast()) };
    assert!(!result.is_null());
    assert_eq!(
        unsafe { crate::ffi::cstr::slice(result) },
        b"fallback-first-message"
    );
    let later = unsafe { gettext_impl(second.as_ptr().cast()) };
    assert!(!later.is_null());
    assert_eq!(unsafe { crate::ffi::cstr::slice(later) }, b"x");
    assert_eq!(
        unsafe { crate::ffi::cstr::slice(result) },
        b"fallback-first-message",
        "a later fallback lookup changed the first fallback result"
    );
}

#[test]
fn rebound_catalog_keeps_previous_result_lifetime() {
    let _guard = TestLock::acquire();
    let state = locale();
    let mut gettext = Gettext::new();
    assert_eq!(
        gettext.bindtextdomain(b"app", Some(b"/first")),
        Some(b"/first".as_slice())
    );
    let first_files = catalog(b"/first", b"app", b"first-translation");
    let (pointer, length) = {
        let result = gettext.dcngettext(
            &first_files,
            &Empty,
            Some(b"app"),
            b"key",
            b"key",
            1,
            LC_MESSAGES,
            &state.global(),
            state.table(),
        );
        assert_eq!(result, b"first-translation");
        (result.as_ptr(), result.len())
    };
    assert_eq!(
        gettext.bindtextdomain(b"app", Some(b"/second")),
        Some(b"/second".as_slice())
    );
    let second_files = catalog(b"/second", b"app", b"second-translation");
    let result = gettext.dcngettext(
        &second_files,
        &Empty,
        Some(b"app"),
        b"key",
        b"key",
        1,
        LC_MESSAGES,
        &state.global(),
        state.table(),
    );
    assert_eq!(result, b"second-translation");
    assert_eq!(
        bytes_at(pointer, length),
        b"first-translation",
        "rebinding the domain changed a previous catalog result"
    );
}

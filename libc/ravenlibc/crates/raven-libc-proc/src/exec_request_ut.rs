// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the `PROC_EXEC` request packing (S752-4a, AT_RAVEN_CWD).

use super::*;

fn word_at(request: &KernelRequest, index: usize) -> u64 {
    let offset = index * 8;
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&request[offset..offset + 8]);
    u64::from_le_bytes(bytes)
}

#[test]
fn the_base_request_keeps_its_documented_offsets() {
    let words = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    let request = encode_request(words, b"");
    assert_eq!(core::mem::size_of::<KernelRequest>(), 104);
    for (index, value) in words.iter().enumerate() {
        assert_eq!(word_at(&request, index), *value, "base word {index}");
    }
}

#[test]
fn an_empty_cwd_sends_the_legacy_flags_word_and_no_extension() {
    let request = encode_request([0; 10], b"");
    assert_eq!(word_at(&request, 10), 0, "legacy flags");
    for index in 11..REQUEST_WORDS_EXTENDED {
        assert_eq!(word_at(&request, index), 0, "extension word {index}");
    }
}

#[test]
fn a_cwd_is_published_in_the_extension_words() {
    let cwd = b"/home/raven";
    let request = encode_request([0; 10], cwd);
    assert_eq!(word_at(&request, 10), EXEC_FLAG_CWD);
    assert_eq!(word_at(&request, 11), cwd.as_ptr() as u64);
    assert_eq!(word_at(&request, 12), cwd.len() as u64);
}

#[test]
fn a_file_request_keeps_the_base_layout_and_sets_the_file_flag() {
    let cwd = b"/";
    let request = encode_file_request(0x1024, [7; 10], cwd);
    assert_eq!(word_at(&request, 0), 0x1024);
    assert_eq!(word_at(&request, 1), 0);
    for (index, value) in [7u64; 10].iter().enumerate().skip(2) {
        assert_eq!(word_at(&request, index), *value, "base word {index}");
    }
    assert_eq!(word_at(&request, 10), EXEC_FLAG_CWD | EXEC_FLAG_FILE);
    assert_eq!(word_at(&request, 11), cwd.as_ptr() as u64);
    assert_eq!(word_at(&request, 12), cwd.len() as u64);
}

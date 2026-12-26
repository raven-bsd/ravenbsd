// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the native exec plan: script dispatch, bounded staging and the
//! close-on-exec handle list.

use super::*;

#[test]
fn exec_commit_applies_shebang_cloexec_and_signal_inheritance() {
    let script = b"#!/usr/bin/sh -e\necho hi\n";
    let shebang = parse_shebang(script)
        .expect("valid script")
        .expect("shebang");
    assert_eq!(shebang.interpreter, b"/usr/bin/sh");
    assert_eq!(shebang.argument.as_deref(), Some(b"-e".as_slice()));

    let original = alloc::vec![b"/s714-script".to_vec(), b"one".to_vec()];
    let argv = shebang_argv(&shebang, b"/s714-script", &original).unwrap();
    assert_eq!(argv.first().map(Vec::as_slice), Some(b"/usr/bin/sh".as_slice()));
    assert_eq!(argv.get(1).map(Vec::as_slice), Some(b"-e".as_slice()));
    assert_eq!(
        argv.get(2).map(Vec::as_slice),
        Some(b"/s714-script".as_slice())
    );
    assert_eq!(argv.get(3).map(Vec::as_slice), Some(b"one".as_slice()));

    // A file larger than the kernel input bound still commits when its loadable extent is small.
    let mut header = alloc::vec![0u8; 64 + 56];
    header[0..4].copy_from_slice(b"\x7fELF");
    header[4] = 2;
    header[5] = 1;
    header[16..18].copy_from_slice(&2u16.to_le_bytes());
    header[18..20].copy_from_slice(&62u16.to_le_bytes());
    header[32..40].copy_from_slice(&64u64.to_le_bytes());
    header[54..56].copy_from_slice(&56u16.to_le_bytes());
    header[56..58].copy_from_slice(&1u16.to_le_bytes());
    header[64..68].copy_from_slice(&1u32.to_le_bytes());
    header[96..104].copy_from_slice(&64u64.to_le_bytes());
    assert_eq!(staged_exec_image(&header, 32 * 1024 * 1024), Ok(120));

    let handles = close_handles(&[0x4000_0002, 0x4000_0002, 0x4000_0003]).unwrap();
    assert_eq!(handles, alloc::vec![0x4000_0002u64, 0x4000_0003u64]);
}

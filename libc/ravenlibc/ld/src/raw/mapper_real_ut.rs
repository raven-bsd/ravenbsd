// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use sys::{CALLS, FAIL};

#[test]
fn text_authority_precedes_header_reads_and_is_released_on_error() {
    let file = LoaderFile {
        handle: 11,
        id: FileId::default(),
    };
    let mut mapper = RealPlatform;
    let result: Result<(), MapErrKind> = RealPlatform::with_text_hold(&file, || {
        mapper.read(&file, 0, &mut [0; 64])?;
        Err(MapErrKind::Io)
    });
    assert_eq!(result, Err(MapErrKind::Io));
    let calls = CALLS.take();
    assert_eq!(calls[0], [sys::MAP, 0, 11, 0, 0, 4096, 0x4001]);
    assert_eq!(calls[1][0], sys::PREAD);
    assert_eq!(calls[2][0], sys::UNMAP);
    FAIL.set(-13);
    let denied: Result<(), MapErrKind> =
        RealPlatform::with_text_hold(&file, || panic!("unexpected read"));
    assert_eq!(denied, Err(MapErrKind::Access));
    assert_eq!(CALLS.take().len(), 1);
}

#[test]
fn full_rx_pages_use_exact_private_file_windows() {
    let mut mapper = RealPlatform;
    for src in [
        MapSource::File {
            file: 7,
            offset: 0x1_0000_2000,
        },
        MapSource::CopyOfFile {
            file: 7,
            offset: 0x1_0000_2000,
            len: 3 * 4096,
        },
    ] {
        mapper
            .map_fixed(0x5000, 3 * 4096, Prot::RX, src)
            .expect("map");
        assert_eq!(
            CALLS.take(),
            [[sys::MAP, 0, 7, 0x1_0000_2000, 0x5000, 3 * 4096, 0x4505]]
        );
    }
}

#[test]
fn only_the_boundary_page_is_private_and_bss_is_anonymous() {
    for prot in [Prot::RX, Prot::RW, Prot::READ] {
        let src = MapSource::CopyOfFile {
            file: 8,
            offset: 0x4000,
            len: 0x3f00,
        };
        RealPlatform
            .map_fixed(0x6000, 0x6000, prot, src)
            .expect("map");
        let bits = usize::from(prot.0);
        assert_eq!(
            CALLS.take(),
            [
                [sys::MAP, 0, 8, 0x4000, 0x6000, 0x3000, 0x4500 | bits],
                [sys::MAP, 0, 8, 0x7f00, 0x9000, 4096, 0x4500 | bits],
                [sys::MAP, 0, NONE, 0, 0xa000, 8192, 0x500 | bits],
            ]
        );
    }
}

#[test]
fn no_file_error_falls_back_to_copy() {
    for errno in [1, 5, 12, 13, 22, 38, 71, 116] {
        FAIL.set(-errno);
        let src = MapSource::File { file: 9, offset: 0 };
        assert!(RealPlatform.map_fixed(0x1000, 4096, Prot::RX, src).is_err());
        assert_eq!(CALLS.take(), [[sys::MAP, 0, 9, 0, 0x1000, 4096, 0x4505]]);
    }
}

#[test]
fn zero_file_bytes_need_only_anonymous_memory() {
    let src = MapSource::CopyOfFile {
        file: 8,
        offset: 0,
        len: 0,
    };
    RealPlatform
        .map_fixed(4096, 8192, Prot::RW, src)
        .expect("bss");
    assert_eq!(CALLS.take(), [[sys::MAP, 0, NONE, 0, 4096, 8192, 0x503]]);
}

#[test]
fn malformed_windows_issue_no_syscalls() {
    for (offset, len, copy) in [
        (1, 4096, 1),
        (0, 4095, 1),
        (0, 4096, 4097),
        (u64::MAX - 4095, 4096, 4096),
    ] {
        let src = MapSource::CopyOfFile {
            file: 8,
            offset,
            len: copy,
        };
        assert_eq!(
            RealPlatform.map_fixed(4096, len, Prot::RX, src),
            Err(MapErrKind::Inval)
        );
        assert!(CALLS.take().is_empty());
    }
}

#[test]
fn reservations_are_inaccessible_and_use_the_kernel_aslr_hint() {
    RealPlatform.reserve(8192).expect("reserve");
    assert_eq!(CALLS.take(), [[sys::MAP, 0, NONE, 0, 0, 8192, 0]]);
}

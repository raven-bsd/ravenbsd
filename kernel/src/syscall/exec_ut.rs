// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests of the production `PROC_EXEC` request decoder.

use super::*;

fn wire(flags: u64) -> [u8; 128] {
    let file = flags & EXEC_FLAG_FILE != 0;
    let words: [u64; 16] = [
        if file { 42 } else { 0x1000 },
        if file { 0 } else { 0x200 },
        0x3000,
        5,
        0x4000,
        1,
        0x5000,
        2,
        0x6000,
        3,
        flags,
        0x7000,
        11,
        43,
        0x8000,
        8,
    ];
    let mut bytes = [0; 128];
    for (out, value) in bytes.chunks_exact_mut(8).zip(words) {
        out.copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

const BASE: u64 = 0x10_000;

fn decode(bytes: &[u8], allowed: &[(usize, usize)]) -> Result<Request, Errno> {
    Request::read(BASE, |address, out| {
        let start = (address - BASE) as usize;
        assert!(
            allowed.contains(&(start, out.len())),
            "unexpected copy at {start}"
        );
        out.copy_from_slice(bytes.get(start..start + out.len()).ok_or(Errno::EFAULT)?);
        Ok(())
    })
}

#[test]
fn exact_length_legacy_and_held_file_records() {
    for flags in [0, EXEC_FLAG_FILE, EXEC_FLAG_FILE | EXEC_FLAG_FD_ACTIONS] {
        let bytes = wire(flags);
        let request = decode(&bytes[..88], &[(0, 88)]).unwrap();
        assert_eq!(request.flags, flags);
        assert_eq!((request.cwd, request.cwd_len, request.script), (0, 0, None));
        if flags == 0 {
            assert_eq!((request.image, request.image_len), (0x1000, 0x200));
        } else {
            assert_eq!((request.image, request.image_len), (42, 0));
        }
        assert_eq!((request.path, request.path_len), (0x3000, 5));
        assert_eq!((request.argv, request.argc), (0x4000, 1));
        assert_eq!((request.envp, request.envc), (0x5000, 2));
        assert_eq!((request.close_list, request.close_count), (0x6000, 3));

        let bytes = wire(flags | EXEC_FLAG_CWD);
        let request = decode(&bytes[..104], &[(0, 88), (88, 16)]).unwrap();
        assert_eq!(
            (request.cwd, request.cwd_len, request.script),
            (0x7000, 11, None)
        );
        assert_eq!(
            decode(&bytes[..103], &[(0, 88), (88, 16)]).unwrap_err(),
            Errno::EFAULT
        );
    }
}

#[test]
fn script_trailer_stays_at_104_when_cwd_is_absent() {
    let flags = EXEC_FLAG_FILE | EXEC_FLAG_SCRIPT;
    for cwd in [0, EXEC_FLAG_CWD] {
        let bytes = wire(flags | cwd);
        let reads: &[(usize, usize)] = if cwd == 0 {
            &[(0, 88), (104, 24)]
        } else {
            &[(0, 88), (88, 16), (104, 24)]
        };
        let request = decode(&bytes, reads).unwrap();
        assert_eq!(request.cwd_len, if cwd == 0 { 0 } else { 11 });
        assert_eq!(
            request.script,
            Some(Script {
                handle: 43,
                prefix: 0x8000,
                len: 8
            })
        );
        assert_eq!(decode(&bytes[..127], reads).unwrap_err(), Errno::EFAULT);
    }
}

#[test]
fn malformed_flags_are_rejected_before_an_extension_copy() {
    for flags in [
        0x10,
        0x11,
        EXEC_FLAG_SCRIPT,
        EXEC_FLAG_CWD | EXEC_FLAG_FD_ACTIONS,
    ] {
        assert_eq!(
            decode(&wire(flags)[..88], &[(0, 88)]).unwrap_err(),
            Errno::EINVAL
        );
    }
}

#[test]
fn extension_pointer_overflow_is_a_bad_address() {
    let bytes = wire(EXEC_FLAG_FILE | EXEC_FLAG_SCRIPT);
    let pointer = u64::MAX - 96;
    let result = Request::read(pointer, |address, out| {
        assert_eq!(address, pointer, "only the base copy can be attempted");
        out.copy_from_slice(&bytes[..88]);
        Ok(())
    });
    assert_eq!(result.unwrap_err(), Errno::EFAULT);
}

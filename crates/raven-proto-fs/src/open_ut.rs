// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the wire open flags.

use super::*;

#[test]
fn wire_bits_are_stable() {
    assert_eq!(WIRE_OPEN_READ, 0x0001);
    assert_eq!(WIRE_OPEN_WRITE, 0x0002);
    assert_eq!(WIRE_OPEN_CREATE, 0x0004);
    assert_eq!(WIRE_OPEN_EXCL, 0x0008);
    assert_eq!(WIRE_OPEN_TRUNC, 0x0010);
    assert_eq!(WIRE_OPEN_APPEND, 0x0020);
    assert_eq!(WIRE_OPEN_DIRECTORY, 0x0040);
    assert_eq!(WIRE_OPEN_NOFOLLOW, 0x0080);
    assert_eq!(WIRE_OPEN_NONBLOCK, 0x0100);
    assert_eq!(WIRE_OPEN_EXEC, 0x0200);
    assert_eq!(WIRE_OPEN_MASK, 0x03ff);
}

#[test]
fn linux_flags_round_trip() {
    let cases = [
        O_RDONLY,
        O_WRONLY,
        O_RDWR,
        O_RDONLY | O_DIRECTORY,
        O_RDONLY | O_NOFOLLOW,
        O_WRONLY | O_TRUNC,
        O_WRONLY | O_APPEND,
        O_RDWR | O_CREAT,
        O_RDWR | O_CREAT | O_EXCL,
        O_RDWR | O_CREAT | O_EXCL | O_TRUNC | O_APPEND,
        O_RDONLY | O_NONBLOCK,
        O_WRONLY | O_NONBLOCK,
        O_RDWR | O_NONBLOCK | O_APPEND,
    ];
    for flags in cases {
        let wire = OpenFlags::from_linux(flags).expect("valid flags");
        assert_eq!(wire.to_linux(), flags, "flags {flags:#o}");
    }
}

#[test]
fn unknown_bits_are_rejected() {
    assert_eq!(
        OpenFlags::from_wire(0x0400),
        Err(ProtoError::InvalidOpenFlags)
    );
    assert_eq!(
        OpenFlags::from_wire(WIRE_OPEN_READ | 0x8000),
        Err(ProtoError::InvalidOpenFlags)
    );
    assert_eq!(
        OpenFlags::from_linux(O_RDONLY | 0o2000000),
        Err(ProtoError::InvalidOpenFlags)
    );
}

#[test]
fn invalid_combinations_are_rejected() {
    assert_eq!(OpenFlags::from_wire(0), Err(ProtoError::InvalidOpenFlags));
    assert_eq!(
        OpenFlags::from_wire(WIRE_OPEN_EXEC | WIRE_OPEN_READ),
        Err(ProtoError::InvalidOpenFlags)
    );
    assert_eq!(
        OpenFlags::from_wire(WIRE_OPEN_WRITE | WIRE_OPEN_EXCL),
        Err(ProtoError::InvalidOpenFlags)
    );
    assert_eq!(
        OpenFlags::from_wire(WIRE_OPEN_READ | WIRE_OPEN_TRUNC),
        Err(ProtoError::InvalidOpenFlags)
    );
    assert_eq!(
        OpenFlags::from_wire(WIRE_OPEN_READ | WIRE_OPEN_DIRECTORY | WIRE_OPEN_CREATE),
        Err(ProtoError::InvalidOpenFlags)
    );
    assert_eq!(
        OpenFlags::from_wire(WIRE_OPEN_READ | WIRE_OPEN_WRITE | WIRE_OPEN_TRUNC)
            .expect("read-write trunc is valid")
            .to_linux(),
        O_RDWR | O_TRUNC
    );
}

#[test]
fn create_mode_is_0644() {
    let flags = OpenFlags::from_linux(O_RDWR | O_CREAT).expect("flags");
    assert_eq!(flags.create_mode(), Some(0o644));
    assert_eq!(OpenFlags::READ.create_mode(), None);
    assert_eq!(CREATE_FILE_MODE & !DEFAULT_UMASK, 0o644);
}

#[test]
fn accessors_match_the_bits() {
    let exec = OpenFlags::from_wire(WIRE_OPEN_EXEC).expect("execute-only");
    assert_eq!(exec, OpenFlags::EXEC);
    assert!(exec.executable());
    assert!(!exec.readable() && !exec.writable());
    let flags = OpenFlags::from_linux(O_RDWR | O_CREAT | O_TRUNC | O_APPEND).expect("flags");
    assert!(flags.readable());
    assert!(flags.writable());
    assert!(flags.create());
    assert!(!flags.exclusive());
    assert!(flags.truncate());
    assert!(flags.append());
    assert!(!flags.directory());
    assert!(!flags.nofollow());
    assert!(!flags.nonblock());
    assert!(
        OpenFlags::from_linux(O_RDONLY | O_NONBLOCK)
            .expect("nonblock")
            .nonblock()
    );
}

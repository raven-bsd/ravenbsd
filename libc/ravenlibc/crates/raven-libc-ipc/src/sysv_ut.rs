// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;

#[test]
fn ftok_uses_the_posix_bit_layout() {
    assert_eq!(ftok_key(0x1234, 0xbeef, 0x42), 0x4234_beef);
    assert_eq!(ftok_key(0, 0, 0), 0);
    // Only the documented low bits take part.
    assert_eq!(ftok_key(0xabcd, 0x1_2345, 0x7f), 0x7fcd_2345);
}

#[test]
fn ftok_preserves_the_signed_key_pattern() {
    assert_eq!(ftok_key(0, 0, 0x80), -2_147_483_648);
    assert_eq!(ftok_key(0, 0, 0xff), -16_777_216);
}

#[test]
fn the_private_key_is_zero_only() {
    assert!(key_is_private(IPC_PRIVATE));
    assert!(!key_is_private(1));
    assert!(!key_is_private(-1));
}

#[test]
fn sysv_object_service_is_not_faked() {
    assert_eq!(unsupported(), crate::consts::ENOSYS);
}

const OPTION_HEADER: &str = "libc/ravenlibc/include/unistd.h";
const OPTION_MATRIX: &str = "libc/ravenlibc/crates/raven-libc-platform/src/conf/sysconf.rs";

fn repo_source(relative: &str) -> Option<String> {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../");
    std::fs::read_to_string(root.join(relative)).ok()
}

/// The numeric value of one `_XOPEN_*` define in the installed header.
fn header_option(name: &str) -> Option<i64> {
    let text = repo_source(OPTION_HEADER)?;
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("#define")?;
        let mut parts = rest.split_whitespace();
        if parts.next()? != name {
            return None;
        }
        let value = parts.next()?.trim_end_matches(['L', 'l']);
        value.parse().ok()
    })
}

/// The value of one `_XOPEN_*` row in the `POSIX_OPTIONS` profile matrix.
fn matrix_option(name: &str) -> Option<i64> {
    let text = repo_source(OPTION_MATRIX)?;
    let marker = format!("header: \"{name}\"");
    let start = text.find(&marker)?;
    let rest = text.get(start.saturating_add(marker.len())..)?;
    let row = rest.get(..rest.find('}')?)?;
    let marker = "value: ";
    let at = row.find(marker)?;
    let value = row
        .get(at.saturating_add(marker.len())..)?
        .split(|character: char| character == ',' || character.is_whitespace())
        .find(|part| !part.is_empty())?;
    value.parse().ok()
}

#[test]
fn sysv_profile_answer_matches_the_implemented_surface() {
    let header = header_option("_XOPEN_UNIX");
    let matrix = matrix_option("_XOPEN_UNIX");
    assert_eq!(
        header, matrix,
        "<unistd.h> and the sysconf profile matrix disagree on _XOPEN_UNIX"
    );
    // A positive XSI claim is only valid when the object calls have a real implementation:
    // shared IDs, permission checks and IPC_RMID. The seven compat exports still answer
    // `sysv::unsupported()`, so the profile must not advertise the facility. When a real
    // provider lands, replace the ENOSYS expectation below and raise the header/matrix
    // value together.
    assert_eq!(
        unsupported(),
        crate::consts::ENOSYS,
        "the SysV object calls are expected to be the explicit unsupported answer"
    );
    assert_eq!(
        header,
        Some(-1),
        "<unistd.h> _XOPEN_UNIX is {header:?} while semget/semop/shmget/shmat/msgget/msgsnd/msgrcv \
         terminate at ENOSYS"
    );
}

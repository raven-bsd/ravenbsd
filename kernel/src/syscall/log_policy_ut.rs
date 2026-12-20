// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn all_users_can_retain_diagnostics() {
    assert_eq!(authorize(0, 40, 1000), Ok(()));
}

#[test]
fn only_init_can_close_boot_console_even_root_cannot_race_it() {
    assert_eq!(authorize(1, 1, 0), Ok(()));
    assert_eq!(authorize(1, 40, 0), Err(Errno::EPERM));
    assert_eq!(authorize(1, 40, 1000), Err(Errno::EPERM));
}

#[test]
fn native_reader_is_privileged_and_unknown_operations_fail_closed() {
    assert_eq!(authorize(2, 40, 0), Ok(()));
    assert_eq!(authorize(2, 40, 1000), Err(Errno::EACCES));
    assert_eq!(authorize(3, 40, 0), Ok(()));
    assert_eq!(authorize(3, 40, 1000), Err(Errno::EACCES));
    assert_eq!(authorize(4, 1, 0), Err(Errno::EINVAL));
}

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! The general POSIX signal alias: SIGPOLL is the pollable-event spelling of
//! SIGIO on the native BSD signal profile.

use raven_libc_abi::signal::{SIGIO, SIGPOLL};

#[test]
fn sigpoll_is_the_posix_sigio_alias() {
    assert_eq!(SIGPOLL, SIGIO);
    assert_eq!(SIGPOLL, 23);
}

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `login_cap`/`auth_*` defaults over the absent `/etc/login.conf` database.

use super::*;

#[test]
fn login_getcapbool_returns_the_caller_default() {
    assert_eq!(login_getcapbool(false, b"ignorenologin", 0), 0);
    assert_eq!(login_getcapbool(false, b"ignorenologin", 1), 1);
    assert_eq!(login_getcapbool(true, b"ignorenologin", 0), 0);
}

#[test]
fn login_getpwclass_has_no_database_class() {
    assert!(login_getpwclass(false).is_null());
    assert!(login_getpwclass(true).is_null());
}

#[test]
fn auth_hostok_and_auth_timeok_default_to_allow() {
    assert_eq!(auth_hostok(false, b"host", b"192.0.2.1"), 1);
    assert_eq!(auth_hostok(true, b"", b""), 1);
    assert_eq!(auth_timeok(false, 0), 1);
    assert_eq!(auth_timeok(true, 1_700_000_000), 1);
}

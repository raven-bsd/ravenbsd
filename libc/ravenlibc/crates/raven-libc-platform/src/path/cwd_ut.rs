// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! cwd cell tests.

use crate::path::DEFAULT_LIMITS;
use crate::path::cwd::Cwd;

#[test]
fn starts_at_root() {
    assert_eq!(Cwd::new().get(), b"/");
}

#[test]
fn pwd_absolute_is_used() {
    let cwd = Cwd::from_pwd(Some(b"/usr/local"));
    assert_eq!(cwd.get(), b"/usr/local");
}

#[test]
fn pwd_relative_is_ignored() {
    let cwd = Cwd::from_pwd(Some(b"usr/local"));
    assert_eq!(cwd.get(), b"/");
}

#[test]
fn pwd_is_normalised() {
    let cwd = Cwd::from_pwd(Some(b"/a//b/../c"));
    assert_eq!(cwd.get(), b"/a/c");
}

#[test]
fn component_paths_keep_dotdot_and_size_the_absolute_name_independently() {
    let cwd = Cwd::from_pwd(Some(b"/deep/subdir"));
    let limits = crate::path::resolve::DEFAULT_LIMITS;
    for (name, want) in [
        (
            b"/proc/snapshot-v1".as_slice(),
            b"/proc/snapshot-v1".as_slice(),
        ),
        (b"link/../file", b"/deep/subdir/link/../file"),
    ] {
        let result = cwd.resolve_components(name, false, &limits).unwrap();
        assert_eq!(result.abs, want);
        assert_eq!(result.abs.capacity(), want.len());
    }
    cwd.set(b"/");
    let result = cwd.resolve_components(b"etc", false, &limits).unwrap();
    assert_eq!(result.abs, b"/etc");
    assert_eq!(result.abs.capacity(), 4);
}

#[test]
fn resolve_uses_the_cwd() {
    let cwd = Cwd::from_pwd(Some(b"/tmp"));
    let resolved = cwd
        .resolve(b"a/b", false, &DEFAULT_LIMITS)
        .expect("resolved");
    assert_eq!(resolved.abs, b"/tmp/a/b");
}

#[test]
fn set_replaces_the_path() {
    let cwd = Cwd::new();
    cwd.set(b"/home/user");
    assert_eq!(cwd.get(), b"/home/user");
}

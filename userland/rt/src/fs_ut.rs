// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the local file-scheme path used by `raven_rt::fs`.

use super::*;

#[test]
fn bare_paths_use_the_file_scheme() {
    assert_eq!(
        file_scheme_path("/tmp/trace".to_string()),
        "file:/tmp/trace"
    );
    assert_eq!(
        file_scheme_path("file:/tmp/trace".to_string()),
        "file:/tmp/trace"
    );
    assert_eq!(file_scheme_path("tty:console".to_string()), "tty:console");
}

#[test]
fn stat_uses_open_only_for_root_relative_and_trailing_slash_paths() {
    assert!(stat_opens_path("/"));
    assert!(stat_opens_path("file:/"));
    assert!(stat_opens_path("relative"));
    assert!(stat_opens_path("file:/tmp/dir/"));
    assert!(!stat_opens_path("file:/tmp/fifo"));
    assert!(!stat_opens_path("/tmp/fifo"));
}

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

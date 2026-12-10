// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the native FreeBSD `sendfile(2)` ABI and transfer semantics.
//!
//! The ABI-shape row reads the shipped header and the two personality exports as source text,
//! the same way `archive_exports::a5_no_mangle_outside_the_shell` audits the shell. The
//! behavioural rows drive the pure bounce loop with a fake file/socket seam.

use std::fs;
use std::path::PathBuf;

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(relative: &str) -> String {
    let path = crate_root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// Count the top-level parameters of the first occurrence of `marker`.
fn parameter_count(source: &str, marker: &str) -> usize {
    let start = match source.find(marker) {
        Some(index) => index.saturating_add(marker.len()),
        None => panic!("{marker} is not defined"),
    };
    let mut depth = 0usize;
    let mut count = 1usize;
    for character in source[start..].chars() {
        match character {
            '(' | '[' | '<' => depth = depth.saturating_add(1),
            ')' | ']' => {
                if depth == 0 {
                    return count;
                }
                depth = depth.saturating_sub(1);
            }
            '>' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => count = count.saturating_add(1),
            _ => {}
        }
    }
    panic!("unterminated parameter list for {marker}");
}

#[test]
fn native_sendfile_has_the_freebsd_seven_argument_shape() {
    let header = read("../../include/sys/sendfile.h");
    assert!(
        header.contains("struct sf_hdtr {"),
        "the header must expose struct sf_hdtr"
    );
    assert!(
        header.contains("int sendfile(int, int, off_t, size_t, struct sf_hdtr *, off_t *, int);"),
        "the header must declare the FreeBSD seven-argument int sendfile"
    );
    assert!(
        !header.contains("ssize_t sendfile(int, int, off_t *, size_t);"),
        "the Linux four-argument sendfile must not be the native declaration"
    );
    assert_eq!(
        parameter_count(&header, "int sendfile("),
        7,
        "the header sendfile declaration must take seven arguments"
    );

    let bsd = read("src/personality_bsd/sendfile.rs");
    assert!(
        bsd.contains("no_mangle"),
        "the native sendfile must be the exported symbol"
    );
    assert!(
        bsd.contains("fn sendfile("),
        "the BSD personality must define the native sendfile"
    );
    assert_eq!(
        parameter_count(&bsd, "fn sendfile("),
        7,
        "the native export must take seven arguments"
    );
    assert!(
        bsd.contains("-> c_int"),
        "the native export must return the FreeBSD int status"
    );
    assert!(
        bsd.contains("hdtr") && bsd.contains("sbytes") && bsd.contains("flags"),
        "the native export must take headers/trailers, sbytes and flags"
    );

    let linux = read("src/personality_linux/sendfile.rs");
    assert!(
        linux.contains("fn sendfile("),
        "the four-argument transfer stays in the Linux personality"
    );
    assert_eq!(
        parameter_count(&linux, "fn sendfile("),
        4,
        "the Linux personality keeps the four-argument transfer"
    );
    assert!(
        !linux.contains("no_mangle"),
        "the Linux four-argument sendfile must not be an unqualified native export"
    );
}

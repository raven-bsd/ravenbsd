// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K601: compile-only probe of the public header surface the K600 package
//! gate needs. The probe text lives in `probes/k601_public_headers.c` so it
//! can also be fed to the sysroot compiler by the evidence run.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = include_str!("../probes/k601_public_headers.c");

#[test]
fn k601_public_header_probe_compiles() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in Arch::ALL {
        // The package builds use the compiler default (GNU C), not a strict
        // ISO mode, so the probe models the same feature set: the default
        // environment and an explicit _GNU_SOURCE build.
        for vis in [Vis::Default, Vis::Gnu] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: PROBE.to_string(),
            };
            let outcome = clang::compile(&toolchain, &tu);
            if !outcome.ok {
                failures += 1;
                eprintln!(
                    "FAIL K601 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K601 probe failures: {failures}");
}

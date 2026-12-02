// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K623: header contract probe for the BSD `fmtcheck` declaration.
//! The C source is embedded; the product tree stays C-free.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K623: FreeBSD `include/stdio.h` declares
 * `const char *fmtcheck(const char *, const char *) __format_arg(2);`
 * in the BSD-visible block. The exact type is pinned by the function-pointer
 * assignment.
 */
#include <stdio.h>

int main(void)
{
	const char *(*check)(const char *, const char *) = fmtcheck;
	const char *picked = check("%d", "%d");

	return picked == (const char *)0;
}
"#;

const STRICT_PROBE: &str = r#"
/* `fmtcheck` is BSD-only; a strict environment must not declare it. */
#include <stdio.h>

int main(void)
{
	return fmtcheck("%d", "%d") == (const char *)0;
}
"#;

#[test]
fn k623_fmtcheck_declaration_is_bsd_visible() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in [Arch::X86_64, Arch::Aarch64] {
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
                    "FAIL K623 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K623 probe failures: {failures}");
}

#[test]
fn k623_fmtcheck_is_hidden_in_strict_environments() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut compilable = Vec::new();
    for arch in [Arch::X86_64, Arch::Aarch64] {
        for vis in [Vis::Ansi, Vis::PosixStrict] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: STRICT_PROBE.to_string(),
            };
            let outcome = clang::compile(&toolchain, &tu);
            if outcome.ok {
                compilable.push(format!("{arch} {}", vis.name()));
            } else if !outcome.stderr.contains("fmtcheck") {
                panic!(
                    "K623 strict probe {arch} {} failed for an unrelated reason:\n{}",
                    vis.name(),
                    outcome.stderr
                );
            }
        }
    }
    assert!(
        compilable.is_empty(),
        "`fmtcheck` must be BSD-visible only: {compilable:?}"
    );
}

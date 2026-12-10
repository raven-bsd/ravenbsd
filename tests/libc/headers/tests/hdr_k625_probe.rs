// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K625: the BSD-visible `<signal.h>` declares the legacy 32-bit mask calls
//! `sigblock` and `sigsetmask`. The C source is embedded; the product tree
//! stays C-free.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K625: FreeBSD `include/signal.h` and NetBSD `include/signal.h` declare the
 * legacy mask calls under __BSD_VISIBLE as `int (int)`. Binding each name to
 * an exactly typed function pointer proves the public declaration and type.
 */
#include <signal.h>

static int (*const probe_sigblock)(int) = sigblock;
static int (*const probe_sigsetmask)(int) = sigsetmask;

int main(void)
{
	return probe_sigblock(0) + probe_sigsetmask(0);
}
"#;

const HIDDEN: &str = r#"
/* K625: the legacy mask calls are BSD-only. A strict POSIX/XSI/ANSI
 * translation unit must not see them. */
#include <signal.h>

int main(void)
{
	return sigblock(0) + sigsetmask(0);
}
"#;

#[test]
fn k625_bsd_mask_declarations_compile() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in Arch::ALL {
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
                    "FAIL K625 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K625 probe failures: {failures}");
}

#[test]
fn k625_bsd_mask_declarations_hidden_in_strict_modes() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut compilable = Vec::new();
    for arch in Arch::ALL {
        for vis in [Vis::PosixStrict, Vis::XopenStrict, Vis::Ansi] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: HIDDEN.to_string(),
            };
            if clang::compile(&toolchain, &tu).ok {
                compilable.push(format!("{arch} {}", vis.name()));
            }
        }
    }
    assert!(
        compilable.is_empty(),
        "the BSD mask calls must stay hidden in strict modes: {compilable:?}"
    );
}

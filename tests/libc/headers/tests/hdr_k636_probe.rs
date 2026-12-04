// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K636: `<unistd.h>` declares `getdtablecount` with the BSD visibility guard
//! and the donor contract `int getdtablecount(void)`.
//!
//! The probe is compiled for x86-64 and AArch64 exactly like the rest of the
//! header matrix, so a wrong return type, a wrong parameter list or a missing
//! declaration is a compile error.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

/// The declaration must have the donor signature `int getdtablecount(void)`:
/// the address is taken through an exactly typed function pointer and the
/// function is called with no arguments.
const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K636: OpenBSD include/unistd.h declares `int getdtablecount(void)` under
 * __BSD_VISIBLE; lib/libc/sys/getdtablecount.2 documents that it returns the
 * number of file descriptors the process currently has open.
 */
#include <unistd.h>

int (*k636_contract(void))(void)
{
	return &getdtablecount;
}

int k636_call(void)
{
	return getdtablecount();
}

int main(void)
{
	return k636_contract()() + k636_call();
}
"#;

/// The same use of the symbol must not compile when `__BSD_VISIBLE` is off.
const HIDDEN: &str = r#"
#include <unistd.h>

int (*k636_hidden(void))(void)
{
	return &getdtablecount;
}

int main(void)
{
	return k636_hidden()();
}
"#;

const ARCHES: [Arch; 2] = [Arch::X86_64, Arch::Aarch64];

#[test]
fn k636_declaration_matches_the_bsd_contract() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in ARCHES {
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
                    "FAIL K636 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K636 probe failures: {failures}");
}

#[test]
fn k636_declaration_is_hidden_outside_the_bsd_scope() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut compilable = Vec::new();
    for arch in ARCHES {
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
        "getdtablecount must stay hidden outside __BSD_VISIBLE: {compilable:?}"
    );
}

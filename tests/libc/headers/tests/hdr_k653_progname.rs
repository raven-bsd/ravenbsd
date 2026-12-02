// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K653: `<errno.h>` must declare `__progname` as the mutable `char *` pointer
//! the permissive BSD donor defines, so OpenBSD sources that legally declare
//! `extern char *__progname;` (openntpd `src/log.c:55`, `compat/progname.c`)
//! compile against the public header.
//!
//! The probe is compiled for x86-64 and AArch64 in the default and GNU
//! visibility modes. `_Generic` asserts the exact declared type, so a `const
//! char *` regression is a compile error rather than a warning that a build
//! could silence. The declaration must stay hidden outside `__BSD_VISIBLE`,
//! as the existing visibility matrix requires.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

/// The declaration must be exactly `char *__progname`, and the object must be
/// assignable through that type.
const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K653: OpenBSD lib/libc/gen/setprogname.c defines `char *__progname`; the
 * public declaration must carry the same mutable type.
 */
#include <errno.h>

_Static_assert(_Generic(__progname, char *: 1, default: 0),
    "K653: __progname must be declared as char *");

char *k653_progname(void)
{
	return __progname;
}

int main(void)
{
	__progname = (char *)0;
	return k653_progname() != (char *)0;
}
"#;

/// The same use of the symbol must not compile when `__BSD_VISIBLE` is off.
const HIDDEN: &str = r#"
#include <errno.h>

char *k653_hidden(void)
{
	return __progname;
}

int main(void)
{
	return k653_hidden() != (char *)0;
}
"#;

const ARCHES: [Arch; 2] = [Arch::X86_64, Arch::Aarch64];

#[test]
fn k653_progname_is_a_mutable_char_pointer() {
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
                    "FAIL K653 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K653 probe failures: {failures}");
}

#[test]
fn k653_progname_stays_hidden_outside_the_bsd_scope() {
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
        "__progname must stay hidden outside __BSD_VISIBLE: {compilable:?}"
    );
}

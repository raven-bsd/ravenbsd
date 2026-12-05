// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K633: the strict-ISO `<fcntl.h>` file-descriptor calls stay visible, and the
//! FreeBSD `chflags(2)` surface is present for the default BSD environment.
//!
//! Expat's `xmlwf` is compiled with `-std=c99` and calls `open`/`creat`; the
//! K654 change removed the `__STRICT_ANSI__` exception and the package stopped
//! compiling. The first probe is the regression test for that exact call.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const STRICT_POSIX_FD: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <fcntl.h>

int probe(const char *path)
{
	int fd = open(path, O_RDONLY);
	(void)creat(path, 0600);
	(void)fcntl(fd, F_GETFD);
	return fd;
}
"#;

const BSD_CHFLAGS: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <sys/stat.h>

_Static_assert(UF_NODUMP == 0x00000001, "UF_NODUMP donor value");
_Static_assert(UF_IMMUTABLE == 0x00000002, "UF_IMMUTABLE donor value");
_Static_assert(SF_IMMUTABLE == 0x00020000, "SF_IMMUTABLE donor value");

int probe(int fd, const char *path)
{
	(void)fchflags(fd, UF_NODUMP);
	(void)lchflags(path, SF_IMMUTABLE);
	(void)chflags(path, UF_APPEND);
	return 0;
}
"#;

const HIDDEN_CHFLAGS: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * The chflags family is a BSD extension; a strict ISO translation unit must
 * not see the declarations.
 */
#include <sys/stat.h>

int main(void)
{
	return (int)fchflags(0, 0);
}
"#;

#[test]
fn k633_strict_iso_fcntl_fd_calls_compile() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in Arch::ALL {
        for lang in [Lang::C11, Lang::C17, Lang::C23] {
            let tu = Tu {
                arch,
                lang,
                vis: Vis::Default,
                source: STRICT_POSIX_FD.to_string(),
            };
            let outcome = clang::compile(&toolchain, &tu);
            if !outcome.ok {
                failures += 1;
                eprintln!(
                    "FAIL K633 strict fd probe {arch} {}:\n{}\nargs: {:?}",
                    lang.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "strict ISO <fcntl.h> failures: {failures}");
}

#[test]
fn k633_bsd_chflags_surface_compiles() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in Arch::ALL {
        for vis in [Vis::Default, Vis::Gnu] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: BSD_CHFLAGS.to_string(),
            };
            let outcome = clang::compile(&toolchain, &tu);
            if !outcome.ok {
                failures += 1;
                eprintln!(
                    "FAIL K633 chflags probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "BSD chflags probe failures: {failures}");
}

#[test]
fn k633_strict_iso_hides_bsd_chflags() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in Arch::ALL {
        let tu = Tu {
            arch,
            lang: Lang::C11,
            vis: Vis::Default,
            source: HIDDEN_CHFLAGS.to_string(),
        };
        let outcome = clang::compile(&toolchain, &tu);
        if outcome.ok {
            failures += 1;
            eprintln!("FAIL K633 strict chflags probe {arch} unexpectedly compiled");
        }
    }
    assert_eq!(
        failures, 0,
        "strict chflags visibility failures: {failures}"
    );
}

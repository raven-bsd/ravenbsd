// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K603: the GNU argz header contract.  The probe uses `error_t` from
//! `<argz.h>` and every function the libltdl fallback needs.  The probe is C
//! source fed to clang from a string; the product tree stays C-free.  The
//! link half of the contract is K604's `argz_*` symbols and is recorded as a
//! separate evidence command until that ticket lands.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
#include <argz.h>
#include <stddef.h>

static error_t probe(void)
{
	char *argz = 0;
	size_t len = 0;
	error_t error;

	error = argz_create_sep("one:two", ':', &argz, &len);
	error = argz_append(&argz, &len, "three", 5);
	error = argz_add(&argz, &len, "four");
	error = argz_insert(&argz, &len, argz, "zero");
	(void)argz_count(argz, len);
	(void)argz_next(argz, len, (char *)0);
	argz_stringify(argz, len, ':');
	return error;
}

int main(void)
{
	return probe() != 0;
}
"#;

const MISSING_SYMBOL: &str = r#"
#include <argz.h>
int main(void)
{
	return argz_symbol_that_does_not_exist();
}
"#;

#[test]
fn k603_argz_header_compiles() {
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
                    "FAIL K603 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K603 probe failures: {failures}");
}

#[test]
fn k603_missing_argz_symbol_fails() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let tu = Tu {
        arch: Arch::X86_64,
        lang: Lang::Gnu17,
        vis: Vis::Default,
        source: MISSING_SYMBOL.to_string(),
    };
    let outcome = clang::compile(&toolchain, &tu);
    assert!(
        !outcome.ok,
        "a symbol not declared by <argz.h> must not compile:\n{}",
        outcome.stderr
    );
}

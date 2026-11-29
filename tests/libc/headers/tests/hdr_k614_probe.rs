// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K614: header contract probe for `S_ISREG`, `alloca`, `fileno` and `_fileno`.
//! The C source is embedded; the product tree stays C-free.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K614: compile the public header contract the K600 gate must classify as a
 * compile probe rather than a link symbol.
 */
#include <sys/stat.h>
#include <alloca.h>
#include <stdio.h>

#ifndef S_ISREG
#error "S_ISREG must be a public macro"
#endif
#ifndef alloca
#error "alloca must be the compiler builtin macro"
#endif

static void probe_alloca(void)
{
	void *memory = alloca(16);

	(void)memory;
}

int main(void)
{
	mode_t mode = S_IFREG;
	FILE *file = stdin;
	int descriptor = fileno(file);

	(void)descriptor;
	if (!S_ISREG(mode))
		return 1;
	probe_alloca();
	return _fileno(file);
}
"#;

#[test]
fn k614_public_header_probe_compiles() {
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
                    "FAIL K614 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K614 probe failures: {failures}");
}

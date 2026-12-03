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
 * compile probe rather than a link symbol. `S_ISREG` and `alloca` are macros or
 * compiler builtins; `fileno` is the public function. `_fileno` is not public
 * and must not be declared to satisfy the classifier.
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
	return 0;
}
"#;

const PRIVATE_FILENO: &str = r#"
/* `_fileno` is not a public RavenBSD symbol; this source must not compile. */
#include <stdio.h>

int main(void)
{
	return _fileno(stdin);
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

#[test]
fn k614_private_fileno_is_not_public() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut compilable = Vec::new();
    for arch in [Arch::X86_64, Arch::Aarch64] {
        for vis in [Vis::Default, Vis::Gnu] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: PRIVATE_FILENO.to_string(),
            };
            if clang::compile(&toolchain, &tu).ok {
                compilable.push(format!("{arch} {}", vis.name()));
            }
        }
    }
    assert!(
        compilable.is_empty(),
        "`_fileno` must not be public: {compilable:?}"
    );
}

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K635: the shared BSD libc declarations the package builds need:
//! `arc4random_uniform` and `freezero` in `<stdlib.h>` and `adjfreq` in
//! `<sys/time.h>`. The probe proves the OpenBSD/FreeBSD types and the
//! `__BSD_VISIBLE` guard on x86_64 and aarch64.

use raven_libc_hdrcheck::clang::{self, Arch, Tu};
use raven_libc_hdrcheck::matrix;

/// The exact donor prototypes, assigned to function pointers so a wrong
/// return or parameter type fails the probe.
const TYPED_PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K635: <stdlib.h> and <sys/time.h> declare the shared BSD functions with
 * these donor types. The declarations are compile-only here; the runtime
 * symbols are not part of this ticket.
 */
#include <stdlib.h>
#include <sys/time.h>

void probe_types(uint32_t value, void *buffer, size_t length,
    const int64_t *in, int64_t *out)
{
	uint32_t (*uniform)(uint32_t) = arc4random_uniform;
	void (*zero)(void *, size_t) = freezero;
	int (*freq)(const int64_t *, int64_t *) = adjfreq;

	(void)uniform(value);
	zero(buffer, length);
	(void)freq(in, out);
}

int main(void)
{
	return 0;
}
"#;

/// The three declarations, with the header that owns each.
const SYMBOLS: [(&str, &str); 3] = [
    ("stdlib.h", "arc4random_uniform"),
    ("stdlib.h", "freezero"),
    ("sys/time.h", "adjfreq"),
];

#[test]
fn k635_shared_bsd_declarations() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let visible = ["default", "gnu", "cxx17", "cxx20"];
    let hidden = ["posix", "xopen", "c11", "c23", "ansi"];
    let mut failures = 0;

    for arch in [Arch::X86_64, Arch::Aarch64] {
        for mode_name in visible {
            let (lang, vis) = matrix::mode(mode_name).expect("mode");
            let tu = Tu {
                arch,
                lang,
                vis,
                source: TYPED_PROBE.to_string(),
            };
            let outcome = clang::compile(&toolchain, &tu);
            if !outcome.ok {
                failures += 1;
                eprintln!(
                    "FAIL K635 types {arch} {mode_name}:\n{}\nargs: {:?}",
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }

        for (header, symbol) in SYMBOLS {
            for mode_name in visible {
                let (lang, vis) = matrix::mode(mode_name).expect("mode");
                let outcome = matrix::probe(&toolchain, arch, lang, vis, header, symbol);
                if !outcome.ok {
                    failures += 1;
                    eprintln!(
                        "MUST BE VISIBLE {symbol} {arch} {mode_name}:\n{}",
                        outcome.stderr
                    );
                }
            }
            for mode_name in hidden {
                let (lang, vis) = matrix::mode(mode_name).expect("mode");
                let outcome = matrix::probe(&toolchain, arch, lang, vis, header, symbol);
                if outcome.ok {
                    failures += 1;
                    eprintln!("MUST BE HIDDEN {symbol} {arch} {mode_name}");
                }
            }
        }
    }
    assert_eq!(failures, 0, "K635 probe failures: {failures}");
}

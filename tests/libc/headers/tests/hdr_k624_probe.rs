// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K624: the public `regex_t.re_nsub` contract. The C source is embedded and
//! compiled for every supported architecture, exactly like the rest of the
//! header matrix, so the product tree stays C-free.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K624: the K600 BusyBox and git failures read `regex_t.re_nsub`
 * (`coreutils/expr.c:298`, `pseudo-merge.c:244`). The field must be the
 * donor-shaped second word and the runtime count of parenthesised
 * subexpressions after a successful regcomp.
 */
#include <stddef.h>
#include <regex.h>

_Static_assert(offsetof(regex_t, re_magic) == 0,
    "re_magic must be the first word of regex_t");
_Static_assert(offsetof(regex_t, re_nsub) == sizeof(unsigned long),
    "re_nsub must be the second word of regex_t");
_Static_assert(sizeof(((regex_t *)0)->re_nsub) == sizeof(size_t),
    "re_nsub must hold a size_t count");
_Static_assert(sizeof(regex_t) == 8 * sizeof(unsigned long),
    "regex_t must stay eight words on every supported architecture");
_Static_assert(_Alignof(regex_t) == _Alignof(unsigned long),
    "regex_t must keep the word alignment of the public opaque object");

struct nsub_case {
	const char *pattern;
	size_t want;
};

static size_t probe_nsub(const struct nsub_case *cases, size_t count)
{
	size_t failures = 0;
	size_t index;

	for (index = 0; index < count; index++) {
		regex_t compiled;

		if (regcomp(&compiled, cases[index].pattern, REG_EXTENDED) != 0) {
			failures++;
			continue;
		}
		if (compiled.re_nsub != cases[index].want)
			failures++;
		regfree(&compiled);
	}
	return failures;
}

int main(void)
{
	static const struct nsub_case cases[] = {
		{ "abc", 0 },
		{ "(a)", 1 },
		{ "(a(b))", 2 },
		{ "((a)(b))", 3 },
	};

	if (probe_nsub(cases, sizeof cases / sizeof cases[0]) != 0)
		return 1;
	return 0;
}
"#;

#[test]
fn k624_regex_t_exposes_the_subexpression_count() {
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
                    "FAIL K624 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K624 probe failures: {failures}");
}

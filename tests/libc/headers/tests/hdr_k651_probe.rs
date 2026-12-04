// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K651: `<netinet/in.h>` exposes the BSD IPv4 receive socket options
//! `IP_RECVDSTADDR` and `IP_RECVIF` that dnsmasq needs for its `control` CMSG
//! union (`src/forward.c:1594-1606`, `forward.c:1724`). The C source is
//! embedded and compiled for every supported architecture and both C/C++
//! visibility modes, so the product tree stays C-free.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K651: the NetBSD sys/netinet/in.h 1.115 values are part of the public
 * contract. dnsmasq compiles the IPv4 half of its MSG_CTRUNC union only when
 * both macros are defined, and matches the received cmsg_type against them, so
 * both the presence and the exact value matter.
 */
#include <netinet/in.h>

_Static_assert(IP_RECVDSTADDR == 7,
    "IP_RECVDSTADDR must keep the NetBSD value 7");
_Static_assert(IP_RECVIF == 20,
    "IP_RECVIF must keep the NetBSD value 20");

static int probe_options(void)
{
	return IP_RECVDSTADDR + IP_RECVIF;
}

int main(void)
{
	return probe_options();
}
"#;

const HIDDEN: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K651: the BSD socket options live under __BSD_VISIBLE. A strict POSIX or
 * ANSI translation unit must not see them, matching NetBSD's feature-test
 * boundaries.
 */
#include <netinet/in.h>

#ifdef IP_RECVDSTADDR
#error "IP_RECVDSTADDR must stay inside __BSD_VISIBLE"
#endif
#ifdef IP_RECVIF
#error "IP_RECVIF must stay inside __BSD_VISIBLE"
#endif

int main(void)
{
	return 0;
}
"#;

#[test]
fn k651_bsd_receive_options_compile_with_donor_values() {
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
                    "FAIL K651 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K651 probe failures: {failures}");
}

#[test]
fn k651_bsd_receive_options_hidden_in_strict_modes() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut visible = Vec::new();
    for arch in Arch::ALL {
        for vis in [Vis::PosixStrict, Vis::Ansi] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: HIDDEN.to_string(),
            };
            if !clang::compile(&toolchain, &tu).ok {
                visible.push(format!("{arch} {}", vis.name()));
            }
        }
    }
    assert!(
        visible.is_empty(),
        "the BSD receive options must stay hidden in strict modes: {visible:?}"
    );
}

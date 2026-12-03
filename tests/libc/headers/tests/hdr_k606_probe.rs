// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K606: verify that the selected OpenSSL/toybox BSD configuration does not
//! depend on the Linux-only UAPI headers. The upstream OpenSSL `no-afalgeng`
//! option and the toybox `CONFIG_IFCONFIG`/`CONFIG_TUNCTL` kconfig lines make
//! the Linux-only code paths unreachable; the headers must therefore not be
//! installed.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K606: the BSD/portable OpenSSL and toybox configuration must not expose the
 * Linux-only UAPI headers. Upstream OpenSSL documents `no-afalgeng` and
 * toybox has no BSD implementation for the Linux ifconfig/tunctl applets, so
 * installing either header would claim kernel support that does not exist.
 */
#define __linux__ 1

#if __has_include(<linux/if_alg.h>)
#error "linux/if_alg.h must not be installed for the BSD configuration"
#endif

#if __has_include(<linux/if_tun.h>)
#error "linux/if_tun.h must not be installed for the BSD configuration"
#endif

int main(void)
{
	return 0;
}
"#;

#[test]
fn k606_bsd_config_omits_linux_headers() {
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
                    "FAIL K606 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K606 probe failures: {failures}");
}

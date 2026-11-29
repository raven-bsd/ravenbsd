// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K603: compile-only probe of the Linux-visible statfs/ifreq fields,
//! `error_t`, `crypt` and `ENOMEDIUM`.  The probe is C source fed to clang
//! from a string; the product tree stays C-free.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
#define __linux__ 1
#define __linux 1
#define __need_error_t 1
#include <sys/statfs.h>
#include <net/if.h>
#include <crypt.h>
#include <unistd.h>
#include <errno.h>
#include <stddef.h>
#include <string.h>

_Static_assert(offsetof(struct statfs, f_frsize) == 2344, "statfs f_frsize");
_Static_assert(offsetof(struct statfs, f_namelen) == 2352, "statfs f_namelen");
_Static_assert(sizeof(struct statfs) == 2360, "statfs size");
_Static_assert(sizeof(struct ifreq) == 40, "ifreq size");
_Static_assert(offsetof(struct ifreq, ifr_hwaddr) == 16, "ifreq ifr_hwaddr");
_Static_assert(offsetof(struct ifreq, ifr_qlen) == 16, "ifreq ifr_qlen");
_Static_assert(offsetof(struct ifreq, ifr_ifindex) == 16, "ifreq ifr_ifindex");
_Static_assert(offsetof(struct ifreq, ifr_map) == 16, "ifreq ifr_map");
_Static_assert(offsetof(struct ifreq, ifr_map.mem_start) == 16, "ifreq ifr_map.mem_start");
_Static_assert(offsetof(struct ifreq, ifr_newname) == 16, "ifreq ifr_newname");

static void probe(void)
{
	struct statfs sf;
	struct ifreq ifr;
	error_t error = 0;

	memset(&sf, 0, sizeof sf);
	sf.f_frsize = 4096;
	sf.f_namelen = 255;

	memset(&ifr, 0, sizeof ifr);
	ifr.ifr_hwaddr.sa_family = 0;
	ifr.ifr_qlen = 1;
	ifr.ifr_ifindex = 2;
	ifr.ifr_map.irq = 3;
	ifr.ifr_map.mem_start = 4;
	ifr.ifr_map.base_addr = 5;
	strncpy(ifr.ifr_newname, "x", IFNAMSIZ);

	(void)error;
	(void)crypt("x", "y");
	(void)ENOMEDIUM;
}

int main(void)
{
	probe();
	return 0;
}
"#;

#[test]
fn k603_linux_header_probe_compiles() {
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

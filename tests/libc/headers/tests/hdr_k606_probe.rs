// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K606: compile and ABI probe for the Linux personality `if_alg.h` and
//! `if_tun.h` headers. The C source is embedded exactly like the rest of the
//! header matrix; the product tree stays C-free.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K606: compile-only probe for the Linux personality AF_ALG and tun/tap
 * headers. The numeric assertions are the published Linux ABI values.
 */
#define __linux__ 1
#include <sys/socket.h>
#include <sys/ioctl.h>
#include <stddef.h>
#include <linux/if_alg.h>
#include <linux/if_tun.h>

_Static_assert(AF_ALG == 38, "AF_ALG");
_Static_assert(SOL_ALG == 279, "SOL_ALG");

_Static_assert(sizeof(struct sockaddr_alg) == 88, "sockaddr_alg size");
_Static_assert(offsetof(struct sockaddr_alg, salg_family) == 0, "salg_family");
_Static_assert(offsetof(struct sockaddr_alg, salg_type) == 2, "salg_type");
_Static_assert(offsetof(struct sockaddr_alg, salg_feat) == 16, "salg_feat");
_Static_assert(offsetof(struct sockaddr_alg, salg_mask) == 20, "salg_mask");
_Static_assert(offsetof(struct sockaddr_alg, salg_name) == 24, "salg_name");
_Static_assert(sizeof(struct sockaddr_alg_new) == 24, "sockaddr_alg_new");
_Static_assert(sizeof(struct af_alg_iv) == 4, "af_alg_iv");

_Static_assert(ALG_SET_KEY == 1, "ALG_SET_KEY");
_Static_assert(ALG_SET_IV == 2, "ALG_SET_IV");
_Static_assert(ALG_SET_OP == 3, "ALG_SET_OP");
_Static_assert(ALG_SET_AEAD_ASSOCLEN == 4, "ALG_SET_AEAD_ASSOCLEN");
_Static_assert(ALG_SET_AEAD_AUTHSIZE == 5, "ALG_SET_AEAD_AUTHSIZE");
_Static_assert(ALG_SET_DRBG_ENTROPY == 6, "ALG_SET_DRBG_ENTROPY");
_Static_assert(ALG_SET_KEY_BY_KEY_SERIAL == 7, "ALG_SET_KEY_BY_KEY_SERIAL");
_Static_assert(ALG_OP_DECRYPT == 0, "ALG_OP_DECRYPT");
_Static_assert(ALG_OP_ENCRYPT == 1, "ALG_OP_ENCRYPT");

_Static_assert(sizeof(struct tun_pi) == 4, "tun_pi size");
_Static_assert(offsetof(struct tun_pi, flags) == 0, "tun_pi flags");
_Static_assert(offsetof(struct tun_pi, proto) == 2, "tun_pi proto");
_Static_assert(sizeof(struct tun_filter) == 4, "tun_filter size");

_Static_assert(TUNSETIFF == _IOW('T', 202, int), "TUNSETIFF");
_Static_assert(TUNSETPERSIST == _IOW('T', 203, int), "TUNSETPERSIST");
_Static_assert(TUNSETOWNER == _IOW('T', 204, int), "TUNSETOWNER");
_Static_assert(TUNSETGROUP == _IOW('T', 206, int), "TUNSETGROUP");
_Static_assert(IFF_TUN == 0x0001, "IFF_TUN");
_Static_assert(IFF_TAP == 0x0002, "IFF_TAP");
_Static_assert(IFF_NO_PI == 0x1000, "IFF_NO_PI");
_Static_assert(TUN_F_CSUM == 0x01, "TUN_F_CSUM");

static void probe_alg(void)
{
	struct sockaddr_alg address;
	struct af_alg_iv iv;

	address.salg_family = AF_ALG;
	address.salg_type[0] = 'h';
	address.salg_feat = 0;
	address.salg_mask = 0;
	address.salg_name[0] = 's';
	(void)address;
	iv.ivlen = 0;
	(void)iv;
	(void)ALG_SET_KEY;
	(void)ALG_SET_IV;
	(void)ALG_SET_OP;
	(void)ALG_OP_ENCRYPT;
}

static void probe_tun(void)
{
	struct tun_pi info;
	struct tun_filter filter;

	info.flags = 0;
	info.proto = 0;
	filter.flags = 0;
	filter.count = 0;
	(void)info;
	(void)filter;
	(void)TUNSETIFF;
	(void)IFF_TUN;
	(void)IFF_TAP;
	(void)IFF_NO_PI;
}

int main(void)
{
	probe_alg();
	probe_tun();
	return 0;
}
"#;

#[test]
fn k606_linux_uapi_probe_compiles() {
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

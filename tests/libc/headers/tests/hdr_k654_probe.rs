// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K654: `<netinet/in_var.h>` and `<netinet/if_ether.h>` expose the BSD
//! interface records that dnsmasq's DHCP/BPF backend includes
//! (`src/bpf.c:29,33`). The C source is embedded and compiled for every
//! supported architecture, so the product tree stays C-free.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K654: the NetBSD in_var.h flags and the BSD sockaddr_inarp record are the
 * public contract dnsmasq includes. The values and the record layout are the
 * donor values, so a silent renumbering or field move is a compile failure.
 */
#include <stddef.h>
#include <netinet/in_var.h>
#include <netinet/if_ether.h>

_Static_assert(IN_IFF_TENTATIVE == 0x01,
    "IN_IFF_TENTATIVE must keep the NetBSD value 0x01");
_Static_assert(IN_IFF_DUPLICATED == 0x02,
    "IN_IFF_DUPLICATED must keep the NetBSD value 0x02");
_Static_assert(IN_IFF_DETACHED == 0x04,
    "IN_IFF_DETACHED must keep the NetBSD value 0x04");
_Static_assert(IN_IFF_TRYTENTATIVE == 0x08,
    "IN_IFF_TRYTENTATIVE must keep the NetBSD value 0x08");
_Static_assert(IN_IFF_NOTREADY == (IN_IFF_TRYTENTATIVE | IN_IFF_TENTATIVE | IN_IFF_DUPLICATED),
    "IN_IFF_NOTREADY must combine the donor flags");

_Static_assert(offsetof(struct sockaddr_inarp, sin_len) == 0,
    "sockaddr_inarp.sin_len must stay first");
_Static_assert(offsetof(struct sockaddr_inarp, sin_family) == 1,
    "sockaddr_inarp.sin_family must stay second");
_Static_assert(offsetof(struct sockaddr_inarp, sin_port) == 2,
    "sockaddr_inarp.sin_port must follow the two header bytes");
_Static_assert(offsetof(struct sockaddr_inarp, sin_addr) == 4,
    "sockaddr_inarp.sin_addr must stay at offset 4");
_Static_assert(offsetof(struct sockaddr_inarp, sin_srcaddr) == 8,
    "sockaddr_inarp.sin_srcaddr must stay at offset 8");
_Static_assert(offsetof(struct sockaddr_inarp, sin_tos) == 12,
    "sockaddr_inarp.sin_tos must stay at offset 12");
_Static_assert(offsetof(struct sockaddr_inarp, sin_other) == 14,
    "sockaddr_inarp.sin_other must stay at offset 14");
_Static_assert(sizeof(struct sockaddr_inarp) == 16,
    "sockaddr_inarp must keep the BSD 16-byte record");

_Static_assert(ETHER_ADDR_LEN == 6,
    "ETHER_ADDR_LEN must keep the BSD value 6");
_Static_assert(sizeof(struct ether_arp) == 28,
    "ether_arp must keep the RFC 826 28-byte record");
_Static_assert(sizeof(((struct in_aliasreq *)0)->ifra_name) == IFNAMSIZ,
    "in_aliasreq.ifra_name must keep the interface name size");

static int probe(struct in_aliasreq *req, struct sockaddr_inarp *sinarp)
{
	req->ifra_addr.sin_family = AF_INET;
	req->ifra_broadaddr = req->ifra_addr;
	req->ifra_mask = req->ifra_addr;
	return (int)(sizeof(*req) + sizeof(*sinarp) + sinarp->sin_addr.s_addr);
}

int main(void)
{
	struct in_aliasreq req;
	struct sockaddr_inarp sinarp;

	__builtin_memset(&req, 0, sizeof(req));
	__builtin_memset(&sinarp, 0, sizeof(sinarp));
	return probe(&req, &sinarp);
}
"#;

const HIDDEN_FLAGS: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K654: the BSD interface flags live under __BSD_VISIBLE. A strict POSIX or
 * ANSI translation unit must not see them.
 */
#include <netinet/in_var.h>
#include <netinet/if_ether.h>

#ifdef IN_IFF_TENTATIVE
#error "IN_IFF_TENTATIVE must stay inside __BSD_VISIBLE"
#endif

int main(void)
{
	return 0;
}
"#;

const HIDDEN_ALIASREQ: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K654: struct in_aliasreq is a BSD-only record. Referencing its fields in a
 * strict mode must not compile.
 */
#include <netinet/in_var.h>

int main(void)
{
	struct in_aliasreq req;

	req.ifra_addr.sin_family = AF_INET;
	return (int)req.ifra_addr.sin_family;
}
"#;

const HIDDEN_INARP: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K654: struct sockaddr_inarp is a BSD-only record. Referencing its fields in
 * a strict mode must not compile.
 */
#include <netinet/if_ether.h>

int main(void)
{
	struct sockaddr_inarp sinarp;

	sinarp.sin_addr.s_addr = 0;
	return (int)sinarp.sin_len;
}
"#;

const DNSMASQ_BACKEND: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K654: dnsmasq's BSD DHCP/BPF backend includes <netinet6/in6_var.h> and
 * <net/bpf.h> from src/bpf.c:26-34,246. The donor ioctl records and the
 * data-link type codes are part of the public contract, so a missing header
 * or a renumbered constant is a compile failure.
 */
#include <sys/param.h>
#include <net/if.h>
#include <netinet/in.h>
#include <netinet6/in6_var.h>
#include <net/bpf.h>

_Static_assert(DLT_EN10MB == 1, "DLT_EN10MB must keep the BSD value 1");
_Static_assert(BPF_MAXINSNS == 512, "BPF_MAXINSNS must keep the NetBSD value 512");
_Static_assert(NET_RT_FLAGS == 2, "NET_RT_FLAGS must keep the BSD value 2");
_Static_assert(NET_RT_IFLIST == 3, "NET_RT_IFLIST must keep the BSD value 3");
_Static_assert(IN6_IFF_TENTATIVE == 0x02,
    "IN6_IFF_TENTATIVE must keep the NetBSD value 0x02");

static int probe(struct bpf_program *program, struct bpf_insn *insn,
    struct in6_ifreq *ifr6)
{
	program->bf_len = 1;
	program->bf_insns = insn;
	insn->code = BPF_RET | BPF_K;
	insn->jt = 0;
	insn->jf = 0;
	insn->k = 0;
	ifr6->ifr_ifru.ifru_flags6 = IN6_IFF_TENTATIVE;
	return (int)(BIOCSETIF + BIOCGBLEN + SIOCGIFAFLAG_IN6 + program->bf_len);
}

int main(void)
{
	struct bpf_program program;
	struct bpf_insn insn;
	struct in6_ifreq ifr6;

	__builtin_memset(&program, 0, sizeof(program));
	__builtin_memset(&insn, 0, sizeof(insn));
	__builtin_memset(&ifr6, 0, sizeof(ifr6));
	return probe(&program, &insn, &ifr6);
}
"#;

#[test]
fn k654_dnsmasq_bsd_backend_headers_compile() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in Arch::ALL {
        for vis in [Vis::Default, Vis::Gnu] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: DNSMASQ_BACKEND.to_string(),
            };
            let outcome = clang::compile(&toolchain, &tu);
            if !outcome.ok {
                failures += 1;
                eprintln!(
                    "FAIL K654 backend probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K654 backend probe failures: {failures}");
}

#[test]
fn k654_bsd_network_headers_compile_with_donor_layout() {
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
                    "FAIL K654 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K654 probe failures: {failures}");
}

#[test]
fn k654_bsd_network_headers_hidden_in_strict_modes() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut visible = Vec::new();
    for arch in Arch::ALL {
        for vis in [Vis::PosixStrict, Vis::Ansi] {
            let flags = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: HIDDEN_FLAGS.to_string(),
            };
            if !clang::compile(&toolchain, &flags).ok {
                visible.push(format!("flags {arch} {}", vis.name()));
            }
            for (name, source) in [
                ("in_aliasreq", HIDDEN_ALIASREQ),
                ("sockaddr_inarp", HIDDEN_INARP),
            ] {
                let tu = Tu {
                    arch,
                    lang: Lang::Gnu17,
                    vis,
                    source: source.to_string(),
                };
                if clang::compile(&toolchain, &tu).ok {
                    visible.push(format!("{name} {arch} {}", vis.name()));
                }
            }
        }
    }
    assert!(
        visible.is_empty(),
        "the BSD network records must stay hidden in strict modes: {visible:?}"
    );
}

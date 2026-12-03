// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K634: the public headers expose the four package-facing BSD contracts that the
//! K629 package builds needed: `<assert.h>` re-inclusion, the `dirent.d_ino`
//! compatibility spelling, `struct statfs` through `<sys/mount.h>` and the
//! `pledge` declaration. The C source is embedded and compiled for every
//! supported architecture, exactly like the rest of the header matrix, so the
//! product tree stays C-free.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K634: C99 7.2p1 requires <assert.h> to define the macro on every inclusion,
 * with and without NDEBUG. FreeBSD include/assert.h keeps the macro definitions
 * outside its declaration guard for exactly that reason.
 *
 * The remaining three checks reproduce the K629 package compile failures:
 * dirent.d_ino, struct statfs through <sys/mount.h>, and pledge through
 * <unistd.h>.
 */
#include <assert.h>
#include <stddef.h>

static void probe_assert_first(void)
{
	assert(1);
}

#undef assert
#include <assert.h>

static void probe_assert_reincluded(void)
{
	assert(1);
}

#define NDEBUG
#include <assert.h>
#undef NDEBUG
#include <assert.h>

static void probe_assert_reenabled(void)
{
	assert(1);
}

#include <dirent.h>
#include <sys/mount.h>
#include <unistd.h>

/* RavenBSD: the FreeBSD 133344405 struct statfs layout, 2344 bytes. */
_Static_assert(sizeof(struct statfs) == 2344,
    "struct statfs must keep the FreeBSD layout size");
_Static_assert(offsetof(struct statfs, f_bsize) == 16,
    "f_bsize must follow f_version, f_type and f_flags");
_Static_assert(offsetof(struct statfs, f_bavail) == 48,
    "f_bavail must keep the donor offset");
_Static_assert(offsetof(struct statfs, f_spare) == 112,
    "f_spare must keep the donor offset");
_Static_assert(offsetof(struct statfs, f_namemax) == 184,
    "f_namemax must keep the donor offset");
_Static_assert(offsetof(struct statfs, f_fstypename) == 280,
    "f_fstypename must keep the donor offset");
_Static_assert(offsetof(struct statfs, f_mntfromname) == 296,
    "f_mntfromname must keep the donor offset");
_Static_assert(offsetof(struct statfs, f_mntonname) == 1320,
    "f_mntonname must keep the donor offset");

static void probe_dirent(struct dirent *entry)
{
	entry->d_ino = 0;
	entry->d_fileno = 0;
}

static int probe_pledge(void)
{
	return pledge("stdio", "");
}

int main(void)
{
	struct statfs stats;

	probe_assert_first();
	probe_assert_reincluded();
	probe_assert_reenabled();
	probe_dirent(0);
	stats.f_bsize = 0;
	return (int)stats.f_bsize + probe_pledge();
}
"#;

const HIDDEN: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K634: FreeBSD include/dirent.h exposes the d_ino compatibility spelling
 * under __XSI_VISIBLE only, and OpenBSD include/unistd.h declares pledge
 * under __BSD_VISIBLE only. A strict mode must not see either.
 */
#include <dirent.h>
#include <unistd.h>

static unsigned long probe_dirent(struct dirent *entry)
{
	return (unsigned long)entry->d_ino;
}

int main(void)
{
	return (int)probe_dirent(0) + pledge("stdio", "");
}
"#;

#[test]
fn k634_package_header_gaps_compile() {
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
                    "FAIL K634 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K634 probe failures: {failures}");
}

#[test]
fn k634_bsd_spellings_hidden_in_strict_modes() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut compilable = Vec::new();
    for arch in Arch::ALL {
        for vis in [Vis::PosixStrict, Vis::Ansi] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: HIDDEN.to_string(),
            };
            if clang::compile(&toolchain, &tu).ok {
                compilable.push(format!("{arch} {}", vis.name()));
            }
        }
    }
    assert!(
        compilable.is_empty(),
        "the BSD-only dirent and pledge spellings must stay hidden in strict modes: {compilable:?}"
    );
}

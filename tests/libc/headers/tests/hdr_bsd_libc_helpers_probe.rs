// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K600: `<string.h>` declares the C11 Annex-K `memset_s` under `__EXT1_VISIBLE`
//! with the FreeBSD contract `errno_t memset_s(void *, rsize_t, int, rsize_t)`.
//!
//! libsodium's configure probes `memset_s` at link time and then compiles
//! `sodium/utils.c` against the declaration; a missing declaration is a real
//! package build failure, not a probe that may be skipped.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

/// The donor signature and the two Annex-K typedefs.
const PROBE: &str = r#"
#include <string.h>

errno_t (*k600_contract)(void *, rsize_t, int, rsize_t) = &memset_s;

int k600_call(void)
{
	char buffer[4];
	return memset_s(buffer, sizeof(buffer), 0, sizeof(buffer));
}

int main(void)
{
	char buffer[4];
	return k600_contract(buffer, 0, 0, 0) + k600_call();
}
"#;

/// The same use of the symbol must not compile outside the EXT1 scope.
const HIDDEN: &str = r#"
#include <string.h>

int k600_hidden(void)
{
	return memset_s(0, 0, 0, 0);
}

int main(void)
{
	return k600_hidden();
}
"#;

const ARCHES: [Arch; 2] = [Arch::X86_64, Arch::Aarch64];

/// FreeBSD `<stdlib.h>` maps `alloca` to the compiler builtin so a C99 build
/// does not trip the implicit-declaration diagnostic.
const ALLOCA: &str = r#"
#include <stdlib.h>

int main(void)
{
	void *p = alloca(8);
	return p == 0;
}
"#;

/// FreeBSD `<pwd.h>`/`<grp.h>`: the cached name lookups used by sftp.
const UID_NAMES: &str = r#"
#include <pwd.h>
#include <grp.h>

const char *(*k600_user_from_uid_contract)(uid_t, int) = &user_from_uid;
const char *(*k600_group_from_gid_contract)(gid_t, int) = &group_from_gid;

int main(void)
{
	return k600_user_from_uid_contract(0, 0) != 0 && k600_group_from_gid_contract(0, 0) != 0;
}
"#;

/// FreeBSD `<paths.h>`: the mail spool and mounted-filesystem constants.
const PATHS: &str = r#"
#include <paths.h>

_Static_assert(sizeof(_PATH_MAILDIR) == sizeof("/var/mail"), "K600 _PATH_MAILDIR");
_Static_assert(sizeof(_PATH_MOUNTED) == sizeof("/etc/mtab"), "K600 _PATH_MOUNTED");

int main(void)
{
	return _PATH_MAILDIR[0] != '/' || _PATH_MOUNTED[0] != '/';
}
"#;

/// The OpenBSD `<util.h>` scaled-number pair that libutil exports.
const SCALED: &str = r#"
#include <libutil.h>

int (*k600_fmt_scaled_contract)(long long, char *) = &fmt_scaled;
int (*k600_scan_scaled_contract)(char *, long long *) = &scan_scaled;

int main(void)
{
	char buffer[FMT_SCALED_STRSIZE];
	long long value;
	return k600_fmt_scaled_contract(0, buffer) + k600_scan_scaled_contract(buffer, &value);
}
"#;

/// The FreeBSD `<unistd.h>` close_range contract.
const CLOSE_RANGE: &str = r#"
#include <unistd.h>

int (*k600_close_range_contract)(unsigned int, unsigned int, int) = &close_range;

int main(void)
{
	return k600_close_range_contract(0, 0, 0);
}
"#;

/// The same use of the symbol must not compile outside the BSD scope.
const CLOSE_RANGE_HIDDEN: &str = r#"
#include <unistd.h>

int k600_close_range_hidden(void)
{
	return close_range(0, 0, 0);
}

int main(void)
{
	return k600_close_range_hidden();
}
"#;

/// The FreeBSD `<stdlib.h>` mkostemp contract: the template is mutable and the
/// open flags are an `int`.
const MKOSTEMP: &str = r#"
#include <stdlib.h>

int (*k600_mkostemp_contract)(char *, int) = &mkostemp;

int main(void)
{
	char template[] = "/tmp/k600XXXXXX";
	return k600_mkostemp_contract(template, 0);
}
"#;

/// The same use of the symbol must not compile when neither BSD nor XSI is visible.
const MKOSTEMP_HIDDEN: &str = r#"
#include <stdlib.h>

int k600_mkostemp_hidden(void)
{
	return mkostemp(0, 0);
}

int main(void)
{
	return k600_mkostemp_hidden();
}
"#;

#[test]
fn k600_memset_s_matches_the_c11_contract() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in ARCHES {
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
                    "FAIL K600 memset_s probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K600 memset_s probe failures: {failures}");
}

#[test]
fn k600_memset_s_is_hidden_outside_the_ext1_scope() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut compilable = Vec::new();
    for arch in ARCHES {
        for vis in [Vis::PosixStrict, Vis::XopenStrict, Vis::Ansi] {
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
        "memset_s must stay hidden outside __EXT1_VISIBLE: {compilable:?}"
    );
}

#[test]
fn k600_mkostemp_matches_the_freebsd_contract() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in ARCHES {
        for vis in [Vis::Default, Vis::Gnu, Vis::XopenStrict] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: MKOSTEMP.to_string(),
            };
            let outcome = clang::compile(&toolchain, &tu);
            if !outcome.ok {
                failures += 1;
                eprintln!(
                    "FAIL K600 mkostemp probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K600 mkostemp probe failures: {failures}");
}

#[test]
fn k600_mkostemp_is_hidden_outside_the_bsd_scope() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut compilable = Vec::new();
    for arch in ARCHES {
        for vis in [Vis::PosixStrict, Vis::Ansi] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: MKOSTEMP_HIDDEN.to_string(),
            };
            if clang::compile(&toolchain, &tu).ok {
                compilable.push(format!("{arch} {}", vis.name()));
            }
        }
    }
    assert!(
        compilable.is_empty(),
        "mkostemp must stay hidden outside the BSD/XSI scope: {compilable:?}"
    );
}

#[test]
fn k600_close_range_matches_the_freebsd_contract() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in ARCHES {
        for vis in [Vis::Default, Vis::Gnu] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: CLOSE_RANGE.to_string(),
            };
            let outcome = clang::compile(&toolchain, &tu);
            if !outcome.ok {
                failures += 1;
                eprintln!(
                    "FAIL K600 close_range probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K600 close_range probe failures: {failures}");
}

#[test]
fn k600_close_range_is_hidden_outside_the_bsd_scope() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut compilable = Vec::new();
    for arch in ARCHES {
        for vis in [Vis::PosixStrict, Vis::XopenStrict, Vis::Ansi] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: CLOSE_RANGE_HIDDEN.to_string(),
            };
            if clang::compile(&toolchain, &tu).ok {
                compilable.push(format!("{arch} {}", vis.name()));
            }
        }
    }
    assert!(
        compilable.is_empty(),
        "close_range must stay hidden outside the BSD scope: {compilable:?}"
    );
}

#[test]
fn k600_scaled_number_pair_matches_the_openbsd_contract() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in ARCHES {
        for vis in [Vis::Default, Vis::Gnu] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: SCALED.to_string(),
            };
            let outcome = clang::compile(&toolchain, &tu);
            if !outcome.ok {
                failures += 1;
                eprintln!(
                    "FAIL K600 scaled probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K600 scaled-number probe failures: {failures}");
}

#[test]
fn k600_maildir_constant_matches_the_freebsd_value() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in ARCHES {
        let tu = Tu {
            arch,
            lang: Lang::Gnu17,
            vis: Vis::Default,
            source: PATHS.to_string(),
        };
        let outcome = clang::compile(&toolchain, &tu);
        if !outcome.ok {
            failures += 1;
            eprintln!(
                "FAIL K600 paths probe {arch}:\n{}\nargs: {:?}",
                outcome.stderr,
                clang::clang_args(&toolchain, &tu)
            );
        }
    }
    assert_eq!(failures, 0, "K600 _PATH_MAILDIR probe failures: {failures}");
}

#[test]
fn k600_cached_uid_name_lookups_match_the_freebsd_contract() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in ARCHES {
        for vis in [Vis::Default, Vis::Gnu] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: UID_NAMES.to_string(),
            };
            let outcome = clang::compile(&toolchain, &tu);
            if !outcome.ok {
                failures += 1;
                eprintln!(
                    "FAIL K600 uid-name probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(
        failures, 0,
        "K600 user_from_uid/group_from_gid probe failures: {failures}"
    );
}

#[test]
fn k600_alloca_is_the_compiler_builtin_under_gnu_c() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in ARCHES {
        for vis in [Vis::Default, Vis::Gnu] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: ALLOCA.to_string(),
            };
            let outcome = clang::compile(&toolchain, &tu);
            if !outcome.ok {
                failures += 1;
                eprintln!(
                    "FAIL K600 alloca probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K600 alloca probe failures: {failures}");
}

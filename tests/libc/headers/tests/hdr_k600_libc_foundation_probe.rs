// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K600 libc foundation: compile-only probes for the header contracts the
//! K600-FINAL package rows reached. Each probe reproduces one measured build
//! failure (openssh/openntpd/opensmtpd, ccache/tinyproxy, gettext, jemalloc)
//! so a header regression fails here before it reaches a package build.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

/// openssh `openbsd-compat/bsd-misc.c`, openntpd/openmtpd `log.c`: they
/// declare the dynamic symbol themselves because no public header owns it.
/// `<errno.h>` must not declare `__progname` with any other type.
const PROGNAME: &str = r#"
#include <errno.h>

extern char *__progname;

static const char *k600_progname(void)
{
	return __progname;
}

int main(void)
{
	return k600_progname() == 0;
}
"#;

/// ccache (zstd `pool.c`) and tinyproxy (`loop.c`) compile strict ISO C and
/// still call the POSIX thread entry points; `<pthread.h>` declares them in
/// every mode, exactly like the musl donor.
const PTHREAD_ANSI: &str = r#"
#include <pthread.h>

static pthread_mutex_t k600_mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t k600_cond = PTHREAD_COND_INITIALIZER;

int main(void)
{
	(void)pthread_mutex_lock(&k600_mutex);
	(void)pthread_mutex_unlock(&k600_mutex);
	(void)pthread_cond_broadcast(&k600_cond);
	return pthread_create((pthread_t *)0, (const pthread_attr_t *)0,
	    (void *(*)(void *))0, (void *)0);
}
"#;

/// gettext `gnulib-lib/strerror_r.c`: autoconf probes the exported symbol's
/// return type. The symbol is the POSIX/XSI `int` form, so `_GNU_SOURCE` must
/// not rename it to a `char *` declaration.
const STRERROR_R: &str = r#"
#define _GNU_SOURCE 1
#include <string.h>

static int (*k600_posix_strerror_r)(int, char *, size_t) = strerror_r;

int main(void)
{
	char buffer[8];

	return k600_posix_strerror_r(0, buffer, sizeof buffer);
}
"#;

/// jemalloc `src/jemalloc_cpp.cpp`: it redeclares the C allocator entry points
/// with `__attribute__((nothrow))`, which only matches a system declaration
/// that is `noexcept` in C++, the glibc/FreeBSD convention.
const ALLOC_NOEXCEPT: &str = r#"
#include <stdlib.h>

static_assert(noexcept(malloc(1)), "malloc must be noexcept");
static_assert(noexcept(calloc(1, 1)), "calloc must be noexcept");
static_assert(noexcept(realloc(0, 1)), "realloc must be noexcept");
static_assert(noexcept(free(0)), "free must be noexcept");
static_assert(noexcept(posix_memalign((void **)0, 1, 1)),
    "posix_memalign must be noexcept");

int main(void)
{
	return 0;
}
"#;

/// stress-ng `core-perf.c` builds its tracepoint table unconditionally and
/// fills `perf_event_attr`; the type, flag bitfield, format and counter values
/// are the published Linux uapi ABI and the record is 128 bytes.
const PERF_EVENT_TYPES: &str = r#"
#include <linux/perf_event.h>

_Static_assert(PERF_TYPE_HARDWARE == 0, "PERF_TYPE_HARDWARE");
_Static_assert(PERF_TYPE_SOFTWARE == 1, "PERF_TYPE_SOFTWARE");
_Static_assert(PERF_TYPE_TRACEPOINT == 2, "PERF_TYPE_TRACEPOINT");
_Static_assert(PERF_TYPE_HW_CACHE == 3, "PERF_TYPE_HW_CACHE");
_Static_assert(PERF_TYPE_RAW == 4, "PERF_TYPE_RAW");
_Static_assert(PERF_TYPE_BREAKPOINT == 5, "PERF_TYPE_BREAKPOINT");
_Static_assert(sizeof(struct perf_event_attr) == 128, "attr size");
_Static_assert(PERF_COUNT_HW_CACHE_OP_READ == 0, "cache op");
_Static_assert(PERF_COUNT_HW_CACHE_RESULT_MISS == 1, "cache result");
_Static_assert(PERF_FORMAT_TOTAL_TIME_ENABLED == 1, "read format");

int main(void)
{
	struct perf_event_attr attr;

	attr.type = PERF_TYPE_HARDWARE;
	attr.config = PERF_COUNT_HW_CPU_CYCLES;
	attr.disabled = 1;
	attr.inherit = 1;
	attr.read_format = PERF_FORMAT_TOTAL_TIME_ENABLED |
	    PERF_FORMAT_TOTAL_TIME_RUNNING;
	attr.size = sizeof(attr);
	return attr.size != 128;
}
"#;

fn assert_compiles(source: &str, lang: Lang, vis: Vis) {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in Arch::ALL {
        let tu = Tu {
            arch,
            lang,
            vis,
            source: source.to_string(),
        };
        let outcome = clang::compile(&toolchain, &tu);
        if !outcome.ok {
            failures += 1;
            eprintln!(
                "FAIL probe {arch} {}:\n{}\nargs: {:?}",
                vis.name(),
                outcome.stderr,
                clang::clang_args(&toolchain, &tu)
            );
        }
    }
    assert_eq!(failures, 0, "probe failures: {failures}");
}

#[test]
fn k600_errno_does_not_own_progname() {
    assert_compiles(PROGNAME, Lang::Gnu17, Vis::Default);
}

#[test]
fn k600_pthread_entry_points_are_declared_in_strict_c() {
    assert_compiles(PTHREAD_ANSI, Lang::Gnu17, Vis::Ansi);
}

#[test]
fn k600_strerror_r_is_the_posix_symbol() {
    assert_compiles(STRERROR_R, Lang::Gnu17, Vis::Gnu);
}

#[test]
fn k600_allocators_are_noexcept_in_cxx() {
    assert_compiles(ALLOC_NOEXCEPT, Lang::Cxx17, Vis::Default);
}

#[test]
fn k600_perf_event_types_are_published() {
    assert_compiles(PERF_EVENT_TYPES, Lang::C11, Vis::Default);
}

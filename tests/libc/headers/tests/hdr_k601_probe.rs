// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K601: compile-only probe of the public header surface the K600 package
//! gate needs. The probe is C source fed to clang from a string, exactly like
//! the rest of this header matrix; the product tree stays C-free.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K601: compile-only probe of the public headers the 100-package gate needs.
 * Every item the K600 scoped-fix backlog named is used here, so a missing
 * header, macro, type or declaration is a compile failure.
 */
#include <stdio.h>
#include <fcntl.h>
#include <memory.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <inttypes.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <unistd.h>
#include <utmp.h>
#include <sgtty.h>
#include <argz.h>
#include <mcheck.h>
#include <sys/timex.h>
#include <net/if_dl.h>
#include <obstack.h>
#include <linux/version.h>
#include <linux/futex.h>
#include <linux/unistd.h>
#include <linux/fd.h>
#include <asm/types.h>

static void probe_stdio(void)
{
	FILE *file = 0;

	/* zlib gzlib.c: fcntl.h must not hide the stdio.h SEEK macros. */
	(void)fseek(file, 0, SEEK_SET);
	(void)fseek(file, 0, SEEK_CUR);
	(void)fseek(file, 0, SEEK_END);
}

static void probe_memory(void)
{
	char buffer[8];

	/* sqlite shell.c: legacy <memory.h> is the <string.h> functions. */
	memset(buffer, 0, sizeof buffer);
	memcpy(buffer, "x", 1);
}

static void probe_stat(mode_t mode)
{
	/* nasm and binutils: the stat type macros. */
	(void)(S_ISREG(mode) || S_ISDIR(mode) || S_ISFIFO(mode));
}

static void probe_inttypes(void)
{
	const char *decimal = PRId64;
	const char *scan = SCNu64;

	(void)decimal;
	(void)scan;
	(void)imaxabs((intmax_t)0);
}

static void probe_stdlib(void)
{
	char template[] = "/tmp/k601XXXXXX";
	char resolved[256];
	char *end = 0;

	(void)mkstemp(template);
	(void)realpath("/", resolved);
	(void)strtoll("0", &end, 10);
	(void)setenv("K601_PROBE", "1", 1);
}

static void probe_resource(void)
{
	struct rlimit limit;

	(void)getrlimit(RLIMIT_NOFILE, &limit);
	(void)setrlimit(RLIMIT_NOFILE, &limit);
}

static void probe_unistd(void)
{
	char byte = 0;

	(void)getpagesize();
	(void)getloadavg((double *)0, 0);
	(void)pread(0, &byte, 1, 0);
	(void)ftruncate(0, 0);
}

static void probe_utmp(void)
{
	struct utmp entry;

	memset(&entry, 0, sizeof entry);
	entry.ut_type = USER_PROCESS;
	entry.ut_pid = (pid_t)1;
	entry.ut_line[0] = 't';
	entry.ut_id[0] = 'i';
	entry.ut_user[0] = 'r';
	entry.ut_host[0] = 'h';
	entry.ut_tv.tv_sec = 0;
	entry.ut_tv.tv_usec = 0;
	(void)UT_LINESIZE;
	(void)UT_NAMESIZE;
	(void)UT_HOSTSIZE;
	(void)entry.ut_name[0];
	(void)entry.ut_time;
	(void)getutent();
	(void)pututline(&entry);
	(void)utmpname("/var/run/utmp");
}

static void probe_sgtty(void)
{
	struct sgttyb params;

	memset(&params, 0, sizeof params);
	params.sg_flags = 0;
	(void)gtty(0, &params);
	(void)stty(0, &params);
}

static void probe_argz(void)
{
	char *argz = 0;
	size_t length = 0;
	error_t error = argz_create_sep("one:two", ':', &argz, &length);

	if (error == 0 && argz != 0) {
		(void)argz_count(argz, length);
		(void)argz_next(argz, length, (char *)0);
		free(argz);
	}
}

static void probe_mcheck(void)
{
	(void)mcheck((void (*)(enum mcheck_status))0);
	(void)mcheck_pedantic((void (*)(enum mcheck_status))0);
	mcheck_check_all();
	(void)mprobe(0);
}

static void probe_timex(void)
{
	struct timex clock;
	struct ntptimeval value;

	memset(&clock, 0, sizeof clock);
	clock.modes = ADJ_OFFSET | ADJ_FREQUENCY | ADJ_TICK;
	clock.status = STA_PLL | STA_UNSYNC;
	clock.offset = 0;
	clock.freq = 0;
	clock.tick = 0;
	clock.time.tv_sec = 0;
	clock.time.tv_usec = 0;
	(void)adjtimex(&clock);
	(void)ntp_adjtime(&clock);
	(void)ntp_gettime(&value);
	(void)TIME_OK;
	(void)TIME_ERROR;
}

static void probe_if_dl(void)
{
	struct sockaddr_dl address;

	memset(&address, 0, sizeof address);
	address.sdl_len = (unsigned char)sizeof address;
	address.sdl_family = 0;
	address.sdl_nlen = 0;
	address.sdl_alen = 6;
	(void)LLADDR(&address);
}

static void probe_obstack(void)
{
	struct obstack arena;

	obstack_init(&arena);
	(void)obstack_alloc(&arena, 16);
	obstack_1grow(&arena, 'x');
	obstack_grow(&arena, "ab", 2);
	(void)obstack_finish(&arena);
	obstack_free(&arena, (void *)0);
}

static void probe_linux_personality(void)
{
	__u8 u8 = 0;
	__u16 u16 = 0;
	__u32 u32 = 0;
	__u64 u64 = 0;
	__s8 s8 = 0;
	__s16 s16 = 0;
	__s32 s32 = 0;
	__s64 s64 = 0;
	struct robust_list robust;
	struct floppy_struct floppy;

	(void)u8;
	(void)u16;
	(void)u32;
	(void)u64;
	(void)s8;
	(void)s16;
	(void)s32;
	(void)s64;
	(void)LINUX_VERSION_CODE;
	(void)KERNEL_VERSION(6, 1, 0);
	(void)FUTEX_WAIT_PRIVATE;
	(void)FUTEX_WAKE_PRIVATE;
	(void)FUTEX_CLOCK_REALTIME;
	(void)FUTEX_BITSET_MATCH_ANY;
	(void)__NR_futex;
	(void)SYS_futex;
	robust.next = 0;
	(void)robust;
	memset(&floppy, 0, sizeof floppy);
	(void)floppy.size;
	(void)FDGETPRM;
}

int main(void)
{
	probe_stdio();
	probe_memory();
	probe_stat((mode_t)0);
	probe_inttypes();
	probe_stdlib();
	probe_resource();
	probe_unistd();
	probe_utmp();
	probe_sgtty();
	probe_argz();
	probe_mcheck();
	probe_timex();
	probe_if_dl();
	probe_obstack();
	probe_linux_personality();
	return 0;
}
"#;

#[test]
fn k601_public_header_probe_compiles() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in Arch::ALL {
        // The package builds use the compiler default (GNU C), not a strict
        // ISO mode, so the probe models the same feature set: the default
        // environment and an explicit _GNU_SOURCE build.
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
                    "FAIL K601 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K601 probe failures: {failures}");
}

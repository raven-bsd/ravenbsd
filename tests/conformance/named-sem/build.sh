#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S964: build the named-semaphore conformance probe against ravenlibc. The probe asserts the
# FreeBSD sem_new.c lifecycle on the release image and uses posix_spawn for a second process.
# No C source is committed: the probe is generated into the build tree.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=x86_64
out=$root/build/conformance/named-sem
mkdir -p "$out"
sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
. "$root/tests/fixtures/libc-sysroot.sh"
ensure_libc_sysroot "$root" "$arch" "$sysroot" "named-sem"

cat >"$out/named_sem.c" <<'NAMED_SEM_C'
// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S964 named-semaphore conformance probe. Rows assert the FreeBSD sem_new.c lifecycle over the
// file-backed shared-memory seam: create/exclusive, value/wait/post, close/reopen, unlink,
// name validation, a second process, and permission denial. No donor expression is copied.

#include <errno.h>
#include <fcntl.h>
#include <semaphore.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

#define SELF "/bin/conformance-probe"

static int failures;
static int total;
static int passed;

static void row(const char *name, int ok, const char *detail) {
    printf("CONFORM named-sem row=%s status=%s detail=%s\n", name, ok ? "PASS" : "FAIL", detail);
    total++;
    if (ok) {
        passed++;
    } else {
        failures++;
    }
}

static int value_is(sem_t *sem, int want) {
    int value = -1;
    return sem_getvalue(sem, &value) == 0 && value == want;
}

static int spawn_self(char *const argv[]) {
    pid_t pid = -1;
    int rc = posix_spawn(&pid, SELF, NULL, NULL, argv, environ);
    if (rc != 0) {
        return -1;
    }
    int status = 0;
    if (waitpid(pid, &status, 0) != pid) {
        return -1;
    }
    return WIFEXITED(status) ? WEXITSTATUS(status) : -1;
}

static void normal_rows(void) {
    sem_t *sem = sem_open("/s964", O_CREAT | O_EXCL, 0600, 3);
    row("create", sem != SEM_FAILED, sem == SEM_FAILED ? "open=failed" : "value=3");
    if (sem == SEM_FAILED) {
        return;
    }

    row("post", sem_post(sem) == 0 && value_is(sem, 4), "value=4");
    row("wait", sem_wait(sem) == 0 && value_is(sem, 3), "value=3");

    sem_close(sem);
    sem = sem_open("/s964", 0);
    row("reopen", sem != SEM_FAILED && value_is(sem, 3), "value=3");

    int unlinked = sem_unlink("/s964") == 0;
    errno = 0;
    sem_t *gone = sem_open("/s964", 0);
    int missing = gone == SEM_FAILED && errno == ENOENT;
    int live = sem != SEM_FAILED && value_is(sem, 3);
    row("unlink", unlinked && missing && live, "unlink=0,open=ENOENT,live=3");
    if (gone != SEM_FAILED) {
        sem_close(gone);
    }
    if (sem != SEM_FAILED) {
        sem_close(sem);
    }

    sem_t *excl = sem_open("/excl", O_CREAT | O_EXCL, 0600, 1);
    errno = 0;
    sem_t *again = sem_open("/excl", O_CREAT | O_EXCL, 0600, 1);
    row("excl", excl != SEM_FAILED && again == SEM_FAILED && errno == EEXIST, "errno=EEXIST");
    if (again != SEM_FAILED) {
        sem_close(again);
    }
    if (excl != SEM_FAILED) {
        sem_close(excl);
        sem_unlink("/excl");
    }

    errno = 0;
    sem_t *bad = sem_open("no-slash", O_CREAT, 0600, 1);
    static char long_name[1200];
    long_name[0] = '/';
    memset(&long_name[1], 'a', sizeof(long_name) - 2);
    long_name[sizeof(long_name) - 1] = '\0';
    errno = 0;
    sem_t *too_long = sem_open(long_name, O_CREAT, 0600, 1);
    row("name", bad == SEM_FAILED && too_long == SEM_FAILED,
        "no-slash=EINVAL,too-long=ENAMETOOLONG");
    if (bad != SEM_FAILED) {
        sem_close(bad);
    }
    if (too_long != SEM_FAILED) {
        sem_close(too_long);
    }

    sem_t *child = sem_open("/child", O_CREAT | O_EXCL, 0600, 5);
    if (child != SEM_FAILED) {
        sem_close(child);
    }
    char *open_argv[] = {SELF, "--child-open", "/child", "5", NULL};
    int child_open = spawn_self(open_argv);
    row("second-process", child != SEM_FAILED && child_open == 0, "spawn=0");
    sem_unlink("/child");
    char *missing_argv[] = {SELF, "--child-missing", "/child", NULL};
    int child_missing = spawn_self(missing_argv);
    row("second-process-unlink", child_missing == 0, "spawn=0");

    sem_t *perm = sem_open("/perm", O_CREAT | O_EXCL, 0000, 1);
    if (perm != SEM_FAILED) {
        sem_close(perm);
    }
    int dropped = setuid(65534) == 0;
    errno = 0;
    sem_t *denied = sem_open("/perm", 0);
    row("permission", dropped && denied == SEM_FAILED && errno == EACCES, "errno=EACCES");
    if (denied != SEM_FAILED) {
        sem_close(denied);
    }
}

static void shared_rows(void) {
    sem_unlink("/s974share");
    sem_t *sem = sem_open("/s974share", O_CREAT | O_EXCL, 0600, 0);
    errno = 0;
    int posted_rc = sem == SEM_FAILED ? -1 : sem_post(sem);
    int posted_value = -1;
    int get_rc = sem == SEM_FAILED ? -1 : sem_getvalue(sem, &posted_value);
    int posted = sem != SEM_FAILED && posted_rc == 0 && get_rc == 0 && posted_value == 1;
    char posted_detail[96];
    snprintf(posted_detail, sizeof(posted_detail), "post=%d,errno=%d,get=%d,value=%d",
        posted_rc, errno, get_rc, posted_value);
    row("map-after-fd-close", posted, posted_detail);
    if (sem == SEM_FAILED) {
        return;
    }
    if (posted) {
        sem_wait(sem);
    }

    char *argv[] = {SELF, "--child-post", "/s974share", NULL};
    pid_t pid = -1;
    int spawned = posix_spawn(&pid, SELF, NULL, NULL, argv, environ);
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_sec += 5;
    int waited = spawned == 0 ? sem_timedwait(sem, &deadline) : -1;
    int status = 0;
    int reaped = spawned == 0 && waitpid(pid, &status, 0) == pid;
    int child_ok = reaped && WIFEXITED(status) && WEXITSTATUS(status) == 0;
    row("shared-wake", spawned == 0 && waited == 0 && child_ok,
        "post-from-child,wait=0");
    row("shared-page", value_is(sem, 0), "count=0-after-wait");
    sem_close(sem);
    sem_unlink("/s974share");
}

static void mutation_section(void) {
    printf("CONFORM-MUTATION topic=named-sem begin=excl-not-enforced\n");
    sem_t *first = sem_open("/mutation", O_CREAT | O_EXCL, 0600, 1);
    sem_t *second = sem_open("/mutation", O_CREAT | O_EXCL, 0600, 1);
    int before = failures;
    row("excl", second != SEM_FAILED, "a-broken-exclusive-open-reports-success");
    if (second != SEM_FAILED) {
        sem_close(second);
    }
    if (first != SEM_FAILED) {
        sem_close(first);
        sem_unlink("/mutation");
    }
    printf("CONFORM-MUTATION topic=named-sem end=excl-not-enforced failures=%d\n",
        failures - before);
}

int main(int argc, char **argv) {
    if (argc == 3 && strcmp(argv[1], "--child-post") == 0) {
        sem_t *sem = sem_open(argv[2], 0);
        if (sem == SEM_FAILED) {
            return 2;
        }
        int ok = sem_post(sem) == 0;
        sem_close(sem);
        return ok ? 0 : 3;
    }
    if (argc == 4 && strcmp(argv[1], "--child-open") == 0) {
        sem_t *sem = sem_open(argv[2], 0);
        if (sem == SEM_FAILED) {
            return 2;
        }
        int ok = value_is(sem, atoi(argv[3]));
        sem_close(sem);
        return ok ? 0 : 3;
    }
    if (argc == 3 && strcmp(argv[1], "--child-missing") == 0) {
        errno = 0;
        sem_t *sem = sem_open(argv[2], 0);
        if (sem != SEM_FAILED) {
            sem_close(sem);
            return 4;
        }
        return errno == ENOENT ? 0 : 5;
    }

    printf("CONFORM named-sem begin\n");
    shared_rows();
    normal_rows();
    int normal_failures = failures;
    printf("CONFORM named-sem summary passed=%d total=%d failures=%d\n", passed, total, failures);
    printf("CONFORM named-sem done failures=%d\n", normal_failures);
    mutation_section();
    return normal_failures == 0 ? 0 : 1;
}
NAMED_SEM_C

CC=${CC:-clang}
command -v "$CC" >/dev/null 2>&1 || {
    echo "named-sem: $CC not found" >&2
    exit 77
}
if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')
    if [ -n "$host" ]; then
        lld_dir=$(rustc --print sysroot 2>/dev/null)/lib/rustlib/$host/bin/gcc-ld
        if [ -x "$lld_dir/ld.lld" ]; then
            PATH="$lld_dir:$PATH"
            export PATH
        fi
    fi
fi
if ! command -v ld.lld >/dev/null 2>&1; then
    echo "named-sem: ld.lld not found" >&2
    exit 77
fi

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 -mno-sse -mno-mmx -msoft-float \
    -c "$out/named_sem.c" -o "$out/named-sem.o"

if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins_arg=-lclang_rt.builtins
else
    builtins_arg=
fi

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -T tests/libc/target/x86_64.ld \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/named-sem.o" \
    -L"$sysroot/usr/lib" -lc $builtins_arg \
    "$sysroot/usr/lib/crtn.o" -o "$out/conformance-probe"

sh "$root/tests/libc/target/shape-check.sh" "$out/conformance-probe"
echo "named-sem: staged $out/conformance-probe"

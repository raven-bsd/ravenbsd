/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * P4-EXEC-VM E06 file-based exec control. The parent exercises recoverable
 * preparation failures, writer exclusion, script interpretation, a renamed
 * unlinked descriptor with a moved shared cursor, signal reset and a >8 MiB
 * dynamic PIE through the production libc execve/fexecve wrappers.
 */

#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define SELF "/bin/libc-test"
#define LARGE "/bin/libc-child"

#if defined(__x86_64__)
#if E06_TRACE
static long raw_syscall3(long number, unsigned long a0, unsigned long a1, unsigned long a2)
{
    long result;
    __asm__ volatile("syscall" : "=a"(result)
                     : "a"(number), "D"(a0), "S"(a1), "d"(a2)
                     : "rcx", "r11", "memory");
    return result;
}
#endif
static long debug_write(const char *text, size_t length)
{
    long result;
    __asm__ volatile("syscall"
                     : "=a"(result)
                     : "a"(3L), "D"(text), "S"(length)
                     : "rcx", "r11", "memory");
    return result;
}
static long raw_syscall1(long number, unsigned long argument)
{
    long result;
    __asm__ volatile("syscall"
                     : "=a"(result)
                     : "a"(number), "D"(argument)
                     : "rcx", "r11", "memory");
    return result;
}
static long raw_syscall2(long number, unsigned long a0, unsigned long a1)
{
    long result;
    __asm__ volatile("syscall"
                     : "=a"(result)
                     : "a"(number), "D"(a0), "S"(a1)
                     : "rcx", "r11", "memory");
    return result;
}
static long open_exec_handle(const char *path)
{
    long result;
    register long mode __asm__("r10") = 0;
    __asm__ volatile("syscall"
                     : "=a"(result)
                     : "a"(0x61L), "D"(path), "S"(strlen(path)), "d"(1L), "r"(mode)
                     : "rcx", "r11", "memory");
    return result;
}
#elif defined(__aarch64__)
#if E06_TRACE
static long raw_syscall3(long number, unsigned long a0, unsigned long a1, unsigned long a2)
{
    register long x8 __asm__("x8") = number;
    register unsigned long x0 __asm__("x0") = a0;
    register unsigned long x1 __asm__("x1") = a1;
    register unsigned long x2 __asm__("x2") = a2;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory");
    return (long)x0;
}
#endif
static long debug_write(const char *text, size_t length)
{
    register long x8 __asm__("x8") = 3;
    register long x0 __asm__("x0") = (long)text;
    register long x1 __asm__("x1") = (long)length;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1) : "memory");
    return x0;
}
static long raw_syscall1(long number, unsigned long argument)
{
    register long x8 __asm__("x8") = number;
    register unsigned long x0 __asm__("x0") = argument;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8) : "memory");
    return (long)x0;
}
static long raw_syscall2(long number, unsigned long a0, unsigned long a1)
{
    register long x8 __asm__("x8") = number;
    register unsigned long x0 __asm__("x0") = a0;
    register unsigned long x1 __asm__("x1") = a1;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1) : "memory");
    return (long)x0;
}
static long open_exec_handle(const char *path)
{
    register long x8 __asm__("x8") = 0x61;
    register unsigned long x0 __asm__("x0") = (unsigned long)path;
    register unsigned long x1 __asm__("x1") = strlen(path);
    register unsigned long x2 __asm__("x2") = 1;
    register unsigned long x3 __asm__("x3") = 0;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2), "r"(x3) : "memory");
    return (long)x0;
}
#else
#error "unsupported architecture"
#endif

static void emit(const char *text)
{
    size_t length = strlen(text);
    size_t done = 0;
    while (done < length) {
        ssize_t written = write(1, text + done, length - done);
        if (written > 0) {
            done += (size_t)written;
            continue;
        }
        (void)debug_write(text + done, length - done);
        return;
    }
}

static void emit_errno(const char *label, int error)
{
    char line[192];
    int length = snprintf(line, sizeof(line), "exec-file: FAIL %s errno=%d\n", label, error);
    if (length > 0) {
        emit(line);
    }
}

static void emit_line(const char *label)
{
    char line[256];
    int length = snprintf(line, sizeof(line), "exec-file: %s\n", label);
    if (length > 0) {
        emit(line);
    }
}

static int write_all(int fd, const char *data, size_t length)
{
    size_t done = 0;
    while (done < length) {
        ssize_t count = write(fd, data + done, length - done);
        if (count <= 0) {
            return -1;
        }
        done += (size_t)count;
    }
    return 0;
}

static int write_text(const char *path, const char *text, mode_t mode)
{
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, mode);
    if (fd < 0) {
        return -1;
    }
    int result = write_all(fd, text, strlen(text));
    if (close(fd) != 0) {
        result = -1;
    }
    return result;
}

static int copy_file(const char *source, const char *target)
{
    int input = open(source, O_RDONLY);
    if (input < 0) {
        return -1;
    }
    int output = open(target, O_WRONLY | O_CREAT | O_TRUNC, 0755);
    if (output < 0) {
        close(input);
        return -1;
    }
    unsigned char buffer[65536];
    int result = 0;
    for (;;) {
        ssize_t count = read(input, buffer, sizeof(buffer));
        if (count == 0) {
            break;
        }
        if (count < 0) {
            result = -1;
            break;
        }
        if (write_all(output, (const char *)buffer, (size_t)count) != 0) {
            result = -1;
            break;
        }
    }
    if (close(input) != 0 || close(output) != 0) {
        result = -1;
    }
    return result;
}

static int parse_uint(const char *text)
{
    int value = 0;
    if (text == NULL || *text == '\0') {
        return -1;
    }
    while (*text != '\0') {
        if (*text < '0' || *text > '9') {
            return -1;
        }
        value = value * 10 + (*text - '0');
        text++;
    }
    return value;
}

static int script_mode(int argc, char **argv)
{
    char line[320];
    int length = snprintf(
        line,
        sizeof(line),
        "exec-file: script ok opt=%s path=%s argv0=%s extras=%s,%s argc=%d\n",
        argv[1],
        argc > 2 ? argv[2] : "-",
        argv[0],
        argc > 3 ? argv[3] : "-",
        argc > 4 ? argv[4] : "-",
        argc);
    if (length <= 0) {
        return 1;
    }
    emit(line);
    int ok = 0;
    if (strcmp(argv[1], "script-opt") == 0) {
        ok = argc == 5 && strcmp(argv[0], "/bin/libc-test") == 0 &&
             strcmp(argv[2], "/tmp/exec-script") == 0 && strcmp(argv[3], "one") == 0 &&
             strcmp(argv[4], "two") == 0;
    } else if (strcmp(argv[1], "script-rel-opt") == 0) {
        ok = argc == 4 && strcmp(argv[0], "exec-rel-interp") == 0 &&
             strcmp(argv[2], "./exec-rel-script") == 0 && strcmp(argv[3], "arg") == 0;
    }
    return ok ? 0 : 1;
}

static int pathname_mode(int argc, char **argv)
{
    char line[320];
    sigset_t mask;
    stack_t alternate;
    if (sigprocmask(SIG_SETMASK, NULL, &mask) != 0 || sigismember(&mask, SIGUSR2) != 1 ||
        sigaltstack(NULL, &alternate) != 0 || !(alternate.ss_flags & SS_DISABLE) ||
        getauxval(AT_PAGESZ) != 4096 || getauxval(AT_UID) != getuid() ||
        getauxval(AT_EUID) != geteuid() || getauxval(AT_GID) != getgid() ||
        getauxval(AT_EGID) != getegid()) {
        emit_errno("mask, alternate stack or auxv", errno);
        return 1;
    }
    emit_line("mask, alternate stack and auxv ok");
    struct sigaction previous;
    int sig_default = 0;
    if (sigaction(SIGUSR1, NULL, &previous) == 0) {
        sig_default = previous.sa_handler == SIG_DFL;
    }
    const char *token = getenv("EXEC_FILE_TOKEN");
    const char *pid_text = getenv("EXEC_FILE_PID");
    int pid_match = pid_text != NULL && atoi(pid_text) == (int)getpid();
    int token_match = token != NULL && strcmp(token, "path") == 0;
    int args_match = argc == 4 && strcmp(argv[1], "pathname-child") == 0 &&
                      strcmp(argv[2], "alpha") == 0 && strcmp(argv[3], "beta") == 0;
    int surviving = parse_uint(getenv("EXEC_KEEP_FD"));
    int closed = parse_uint(getenv("EXEC_CLOSE_FD"));
    char byte = 0;
    if (surviving < 0 || closed < 0 || read(surviving, &byte, 1) != 1 || byte != 'p' ||
        fcntl(closed, F_GETFD) != -1 || errno != EBADF) {
        emit_errno("mixed CLOEXEC", errno);
        return 1;
    }
    int length = snprintf(
        line,
        sizeof(line),
        "exec-file: pathname ok pid-match=%d token=%d argc=%d signal=%s\n",
        pid_match,
        token_match,
        argc,
        sig_default ? "default" : "changed");
    if (length > 0) {
        emit(line);
    }
    return pid_match && token_match && args_match && sig_default ? 0 : 1;
}

static int fd_mode(int argc, char **argv)
{
    if (argc != 4) {
        emit_errno("fd argv", EINVAL);
        return 1;
    }
    int fd = parse_uint(argv[2]);
    int expected = parse_uint(argv[3]);
    if (fd < 0 || expected < 0) {
        emit_errno("fd parse", EINVAL);
        return 1;
    }
    off_t offset = lseek(fd, 0, SEEK_CUR);
    struct stat status;
    int stat_ok = fstat(fd, &status) == 0 && S_ISREG(status.st_mode) && status.st_size > 1024;
    int length = 0;
    char line[256];
    if (offset == expected && stat_ok) {
        length = snprintf(
            line,
            sizeof(line),
            "exec-file: renamed fd ok offset=%ld\n",
            (long)offset);
    } else {
        length = snprintf(
            line,
            sizeof(line),
            "exec-file: FAIL renamed fd offset=%ld want=%d stat=%d\n",
            (long)offset,
            expected,
            stat_ok);
    }
    if (length > 0) {
        emit(line);
    }
    return offset == expected && stat_ok ? 0 : 1;
}

static int wait_child(pid_t child, const char *label)
{
    int status = 0;
    if (waitpid(child, &status, 0) != child) {
        emit_errno(label, errno);
        return 1;
    }
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        char line[128];
        int length = snprintf(
            line,
            sizeof(line),
            "exec-file: FAIL %s status=%d\n",
            label,
            status);
        if (length > 0) {
            emit(line);
        }
        return 1;
    }
    char line[128];
    int length = snprintf(line, sizeof(line), "exec-file: %s child ok\n", label);
    if (length > 0) {
        emit(line);
    }
    return 0;
}

static void handler(int signo)
{
    (void)signo;
}

static _Atomic int sibling_alive;
static _Atomic int sibling_stop;
static _Atomic unsigned heartbeat;

static void *sibling_worker(void *unused)
{
    (void)unused;
    sibling_alive = 1;
    struct timespec delay;
    delay.tv_sec = 0;
    delay.tv_nsec = 1000000;
    while (!sibling_stop) {
        ++heartbeat;
        nanosleep(&delay, NULL);
    }
    return (void *)42;
}

static void put_u16(unsigned char *bytes, size_t offset, uint16_t value)
{
    memcpy(bytes + offset, &value, sizeof(value));
}

static void put_u32(unsigned char *bytes, size_t offset, uint32_t value)
{
    memcpy(bytes + offset, &value, sizeof(value));
}

static void put_u64(unsigned char *bytes, size_t offset, uint64_t value)
{
    memcpy(bytes + offset, &value, sizeof(value));
}

static int plan_failure(void)
{
    unsigned char image[120];
    memset(image, 0, sizeof(image));
    memcpy(image, "\x7f" "ELF", 4);
    image[4] = 2;
    image[5] = 1;
    image[6] = 1;
    put_u16(image, 16, 3); /* ET_DYN */
#if defined(__x86_64__)
    put_u16(image, 18, 62);
#elif defined(__aarch64__)
    put_u16(image, 18, 183);
#endif
    put_u32(image, 20, 1);
    const uint64_t user_end = 0x00007FFFFFFFF000ULL;
    uint64_t vaddr = user_end - 0x2000;
    put_u64(image, 24, vaddr);
    put_u64(image, 32, 64);
    put_u16(image, 52, 64);
    put_u16(image, 54, 56);
    put_u16(image, 56, 1);
    put_u32(image, 64, 1); /* PT_LOAD */
    put_u32(image, 68, 5); /* R | X */
    put_u64(image, 72, 0);
    put_u64(image, 80, vaddr);
    put_u64(image, 88, vaddr);
    put_u64(image, 96, 0);
    put_u64(image, 104, 4096);
    put_u64(image, 112, 4096);
    int fd = open("/tmp/exec-plan", O_WRONLY | O_CREAT | O_TRUNC, 0755);
    if (fd < 0 || write_all(fd, (const char *)image, sizeof(image)) != 0 || close(fd) != 0) {
        emit_errno("write plan image", errno);
        return 1;
    }
    char *argv_plan[] = {(char *)"plan", NULL};
    char *empty_env[] = {NULL};
    errno = 0;
    /* The ELF parses as ET_DYN and only the biased load plan rejects the range. */
    if (execve("/tmp/exec-plan", argv_plan, empty_env) != -1 || errno != ENOEXEC) {
        emit_errno("plan failure", errno);
        return 1;
    }
    if (unlink("/tmp/exec-plan") != 0) {
        emit_errno("unlink plan image", errno);
        return 1;
    }
    emit_line("plan failure ok");
    return 0;
}

static int pressure_failure(void)
{
    enum { MAX_HANDLES = 256 };
    static const unsigned long chunks[] = {
        8UL * 1024UL * 1024UL,
        1024UL * 1024UL,
        64UL * 1024UL,
        4096UL,
    };
    uint64_t handles[MAX_HANDLES];
    long image = open_exec_handle("file:" SELF);
    if (image < 0) return 1;
    char trace_token[32] = "off";
#if E06_TRACE
    long session = raw_syscall2(0x210, 0, 0);
    if (session < 0) {
        emit_errno("trace open", (int)-session);
        return 1;
    }
    snprintf(trace_token, sizeof(trace_token), "%ld", session);
    emit_line("signed DTrace session open");
#endif
    int count = 0;
    for (size_t level = 0; level < sizeof(chunks) / sizeof(chunks[0]); level++) {
        for (;;) {
            if (count >= MAX_HANDLES) {
                emit_errno("memobj pressure handles", EMFILE);
                return 1;
            }
            long handle = raw_syscall2(0x43, chunks[level], 0);
            if (handle < 0) {
                if (-handle != ENOMEM) {
                    emit_errno("memobj pressure", (int)-handle);
                    return 1;
                }
                break;
            }
            handles[count++] = (uint64_t)handle;
        }
    }
    if (count == 0) {
        emit_errno("memobj pressure", ENOMEM);
        return 1;
    }
    char *argv_pressure[] = {(char *)"exec-file", (char *)"pressure-child", NULL};
    char *empty_env[] = {NULL};
    errno = 0;
    if (execve(SELF, argv_pressure, empty_env) != -1 || errno != ENOMEM) {
        emit_errno("pressure exec", errno);
        return 1;
    }
    // Release one large object for the new stack and page tables. All other
    // pressure objects and the image description retire inside PROC_EXEC.
    if (count < 2 || raw_syscall1(0x50, handles[0]) != 0) return 1;
    handles[0] = (uint64_t)image;
    char line[128];
    int length = snprintf(line, sizeof(line), "exec-file: pressure failure ok handles=%d\n", count);
    if (length > 0) {
        emit(line);
    }
    char *retry[] = { (char *)"exec-file", (char *)"pressure-retry", trace_token };
    uint64_t request[] = {
        (uint64_t)image, 0, (uintptr_t)SELF, sizeof(SELF) - 1,
        (uintptr_t)retry, 3, 0, 0, (uintptr_t)handles, (uint64_t)count, 2,
    };
#if E06_TRACE
    if (raw_syscall3(0x96, getpid(), 0, 0) || raw_syscall1(0x95, 0) ||
        raw_syscall3(0x91, 1, 0, UINT32_MAX)) {
        emit_line("FAIL native DTrace enable");
        return 1;
    }
#endif
    long result = raw_syscall1(0x6a, (uintptr_t)request);
    emit_errno("pressure retry", (int)-result);
    return 1;
}

static int rollback_rows(void)
{
    const pid_t pid = getpid();
    const uid_t uid = geteuid();
    const gid_t gid = getegid();
    char stage[] = "e06-fail:A";
    char *args[] = { stage, (char *)"never-start" };
    long file = open_exec_handle("file:" LARGE);
    long held = raw_syscall2(0x43, 4096, 0);
    uint64_t list[] = { (uint64_t)file, (uint64_t)held };
    uint64_t request[] = {
        (uint64_t)file, 0, (uintptr_t)LARGE, sizeof(LARGE) - 1,
        (uintptr_t)args, 2, 0, 0, (uintptr_t)list, 2, 2,
    };
    struct sigaction action = {0}, original;
    action.sa_handler = handler;
    if (file < 0 || held < 0 || sigaction(SIGUSR1, &action, &original)) return 1;
    for (char site = 'A'; site <= 'N'; ++site) {
        stage[sizeof(stage) - 2] = site;
        long result = raw_syscall1(0x6a, (uintptr_t)request);
        unsigned start = heartbeat;
        for (int i = 0; i < 1000 && start == heartbeat; ++i) {
            struct timespec delay = {0, 1000000};
            nanosleep(&delay, NULL);
        }
        struct sigaction observed;
        if (result != -ENOMEM || getpid() != pid || uid != geteuid() || gid != getegid() ||
            start == heartbeat || sigaction(SIGUSR1, NULL, &observed) ||
            observed.sa_handler != handler) {
            emit_errno(stage, (int)-result);
            return 1;
        }
    }
    emit_line("14 preparation rollbacks ok");
    /* Warm data and queue capacity are now stable. Refuse each successive
     * actual heap allocation, from request copy through the last reservation.
     * EAGAIN is the pre-commit stop when no more allocation sites remain. */
    stage[sizeof(stage) - 2] = '0';
    unsigned ordinal;
    for (ordinal = 1; ordinal <= 512; ++ordinal) {
        long result = raw_syscall2(0x6a, (uintptr_t)request, 0xe06a110c0000UL | ordinal);
        if (result == -EAGAIN) break;
        struct sigaction observed;
        unsigned start = heartbeat;
        for (int i = 0; i < 1000 && start == heartbeat; ++i) {
            struct timespec delay = {0, 1000000};
            nanosleep(&delay, NULL);
        }
        if (result != -ENOMEM || getpid() != pid || uid != geteuid() || gid != getegid() ||
            start == heartbeat || sigaction(SIGUSR1, NULL, &observed) ||
            observed.sa_handler != handler) {
            char failure[80];
            snprintf(failure, sizeof(failure), "allocation %u", ordinal);
            emit_errno(failure, (int)-result);
            return 1;
        }
    }
    if (ordinal <= 20 || ordinal > 512) return 1;
    if (sigaction(SIGUSR1, &original, NULL) || raw_syscall1(0x50, held) ||
        raw_syscall1(0x50, file)) return 1;
    char line[80];
    snprintf(line, sizeof(line), "heap allocation rollbacks ok count=%u", ordinal - 1);
    emit_line(line);
    return 0;
}

static int failure_rows(void)
{
    char *empty_env[] = {NULL};
    char *argv_bad[] = {(char *)"bad", NULL};

    pthread_t sibling;
    if (pthread_create(&sibling, NULL, sibling_worker, NULL) != 0) {
        emit_errno("pthread sibling", EAGAIN);
        return 1;
    }
    for (int spins = 0; spins < 1000 && !sibling_alive; spins++) {
        struct timespec delay = {0, 1000000};
        nanosleep(&delay, NULL);
    }
    if (!sibling_alive) {
        emit_errno("sibling start", ETIMEDOUT);
        return 1;
    }

    /* Short/malformed metadata leaves the original image intact. */
    if (write_text("/tmp/exec-bad", "not an elf", 0755) != 0) {
        emit_errno("write bad image", errno);
        return 1;
    }
    errno = 0;
    if (execve("/tmp/exec-bad", argv_bad, empty_env) != -1 || errno != ENOEXEC) {
        emit_errno("bad image", errno);
        return 1;
    }
    if (unlink("/tmp/exec-bad") != 0) {
        emit_errno("unlink bad image", errno);
        return 1;
    }
    emit_line("bad image ok");

    if (plan_failure() != 0) {
        return 1;
    }

    /* A live writer must reject the text grant with ETXTBSY. */
    {
        unsigned char page[4096];
        memset(page, 0, sizeof(page));
        memcpy(page, "\x7f" "ELF", 4);
        int create = open("/tmp/exec-busy", O_WRONLY | O_CREAT | O_TRUNC, 0755);
        if (create < 0 || write_all(create, (const char *)page, sizeof(page)) != 0) {
            emit_errno("create busy image", errno);
            return 1;
        }
        close(create);
        int writer = open("/tmp/exec-busy", O_WRONLY);
        if (writer < 0) {
            emit_errno("open writer", errno);
            return 1;
        }
        char *argv_busy[] = {(char *)"/tmp/exec-busy", NULL};
        errno = 0;
        if (execve("/tmp/exec-busy", argv_busy, empty_env) != -1 || errno != ETXTBSY) {
            emit_errno("writer exclusion", errno);
            return 1;
        }
        if (close(writer) != 0 || unlink("/tmp/exec-busy") != 0) {
            emit_errno("cleanup busy image", errno);
            return 1;
        }
    }
    emit_line("writer exclusion ok");

    /* Stack-budget failure after opening the file leaves the image, descriptors
     * and a CLOEXEC-tagged descriptor intact. */
    {
        const size_t chunk = 64 * 1024;
        char *large = malloc(chunk);
        if (large == NULL) {
            emit_errno("malloc argv", ENOMEM);
            return 1;
        }
        memset(large, 'a', chunk);
        large[chunk - 1] = '\0';
        uint64_t argv_huge[] = {(uintptr_t)large, (uintptr_t)large};
        long file = open_exec_handle("file:" SELF);
        long close_handle = raw_syscall2(0x43, 4096, 0);
        if (file < 0 || close_handle < 0) {
            emit_errno("open stack control handles", EIO);
            return 1;
        }
        uint64_t close_list[] = {(uint64_t)close_handle, UINT32_MAX};
        uint64_t request[] = {
            (uint64_t)file, 0, (uintptr_t)SELF, sizeof(SELF) - 1,
            (uintptr_t)argv_huge, 0, 0, 0, (uintptr_t)close_list, 2, 2,
        };
        // A bad entry after a valid one must reject the transaction without closing either.
        long result = raw_syscall1(0x6a, (uintptr_t)request);
        if (result != -EBADF) {
            emit_errno("bad close list", (int)-result);
            return 1;
        }
        request[5] = 2;
        request[9] = 1;
        // Exactly ARG_MAX before adding the path/platform strings: only the kernel stack
        // builder can reject this with E2BIG. The close list is valid and must stay untouched.
        result = raw_syscall1(0x6a, (uintptr_t)request);
        if (result != -E2BIG) {
            emit_errno("stack failure", (int)-result);
            return 1;
        }
        if (raw_syscall1(0x50, (unsigned long)close_handle) < 0 ||
            raw_syscall1(0x50, (unsigned long)file) < 0) {
            emit_errno("descriptor lost", EBADF);
            return 1;
        }
        free(large);
    }
    emit_line("stack failure ok");
    if (rollback_rows() != 0) return 1;

    /* A script whose interpreter is itself a script is refused. */
    if (write_text("/tmp/exec-loop", "#!/tmp/exec-loop\n", 0755) != 0 ||
        write_text("/tmp/exec-inner", "#!/bin/libc-test script-opt\n", 0755) != 0 ||
        write_text("/tmp/exec-outer", "#!/tmp/exec-inner\n", 0755) != 0) {
        emit_errno("write scripts", errno);
        return 1;
    }
    char *argv_loop[] = {(char *)"loop", NULL};
    errno = 0;
    if (execve("/tmp/exec-loop", argv_loop, empty_env) != -1 || errno != ENOEXEC) {
        emit_errno("script recursion", errno);
        return 1;
    }
    errno = 0;
    if (execve("/tmp/exec-outer", argv_loop, empty_env) != -1 || errno != ENOEXEC) {
        emit_errno("script nesting", errno);
        return 1;
    }
    if (unlink("/tmp/exec-loop") != 0 || unlink("/tmp/exec-inner") != 0 ||
        unlink("/tmp/exec-outer") != 0) {
        emit_errno("unlink scripts", errno);
        return 1;
    }
    emit_line("script recursion ok");

    if (!sibling_alive) {
        emit_errno("sibling lost", ESRCH);
        return 1;
    }
    sibling_stop = 1;
    void *sibling_result = NULL;
    if (pthread_join(sibling, &sibling_result) != 0 || sibling_result != (void *)42) {
        emit_errno("sibling join", EIO);
        return 1;
    }
    emit_line("sibling preserved ok");
    pid_t pressure = fork();
    if (pressure == 0) _exit(pressure_failure());
    if (pressure < 0 || wait_child(pressure, "pressure retry") != 0) return 1;
    return 0;
}

static int pathname_child(void)
{
    pid_t child = fork();
    if (child < 0) {
        emit_errno("pathname fork", errno);
        return 1;
    }
    if (child == 0) {
        char pid_text[64];
        char pid_env[96];
        snprintf(pid_text, sizeof(pid_text), "%d", (int)getpid());
        snprintf(pid_env, sizeof(pid_env), "EXEC_FILE_PID=%s", pid_text);
        char *argv[] = {
            (char *)"exec-file",
            (char *)"pathname-child",
            (char *)"alpha",
            (char *)"beta",
            NULL,
        };
        int fds[2];
        if (pipe2(fds, O_CLOEXEC) != 0 || write(fds[1], "p", 1) != 1) {
            emit_errno("CLOEXEC pipe", errno);
            _exit(120);
        }
        int surviving = dup(fds[0]);
        if (surviving < 0 || close(fds[1]) != 0) {
            emit_errno("CLOEXEC duplicate", errno);
            _exit(120);
        }
        char keep_env[40], close_env[40];
        snprintf(keep_env, sizeof(keep_env), "EXEC_KEEP_FD=%d", surviving);
        snprintf(close_env, sizeof(close_env), "EXEC_CLOSE_FD=%d", fds[0]);
        char *envp[] = {pid_env, (char *)"EXEC_FILE_TOKEN=path", keep_env, close_env, NULL};
        /* Leave a live sibling behind: the successful commit must retire it. */
        sibling_alive = 0;
        sibling_stop = 0;
        pthread_t sibling;
        int error = pthread_create(&sibling, NULL, sibling_worker, NULL);
        if (error != 0) {
            emit_errno("success sibling create", error);
            _exit(120);
        }
        for (int spins = 0; spins < 1000 && !sibling_alive; spins++) {
            struct timespec delay = {0, 1000000};
            nanosleep(&delay, NULL);
        }
        if (!sibling_alive) {
            emit_errno("success sibling start", ETIMEDOUT);
            _exit(120);
        }
        static unsigned char alternate_bytes[SIGSTKSZ] __attribute__((aligned(16)));
        stack_t alternate = { .ss_sp = alternate_bytes, .ss_size = sizeof(alternate_bytes) };
        sigset_t mask;
        if (sigemptyset(&mask) || sigaddset(&mask, SIGUSR2) ||
            sigprocmask(SIG_BLOCK, &mask, NULL) || sigaltstack(&alternate, NULL)) {
            emit_errno("prepare mask and alternate stack", errno);
            _exit(121);
        }
        (void)execve(SELF, argv, envp);
        emit_errno("pathname exec", errno);
        _exit(120);
    }
    return wait_child(child, "pathname");
}

static int script_rows(void)
{
    if (write_text("/tmp/exec-script", "#!/bin/libc-test script-opt\n", 0755) != 0 ||
        write_text("/tmp/exec-rel-script", "#!exec-rel-interp script-rel-opt\n", 0755) != 0 ||
        copy_file(SELF, "/tmp/exec-rel-interp") != 0) {
        emit_errno("write script fixtures", errno);
        return 1;
    }
    char *empty_env[] = {NULL};
    char *deny_argv[] = {(char *)"exec-denied", NULL};
    if (write_text("/tmp/exec-script-denied", "#!/bin/libc-test script-opt\n", 0644) != 0 ||
        execve("/tmp/exec-script-denied", deny_argv, empty_env) != -1 || errno != EACCES ||
        unlink("/tmp/exec-script-denied") != 0) {
        emit_errno("script execute permission", errno);
        return 1;
    }

    pid_t child = fork();
    if (child < 0) {
        emit_errno("script fork", errno);
        return 1;
    }
    if (child == 0) {
        char *argv[] = {(char *)"exec-script", (char *)"one", (char *)"two", NULL};
        (void)execve("/tmp/exec-script", argv, empty_env);
        emit_errno("script exec", errno);
        _exit(121);
    }
    if (wait_child(child, "script") != 0) {
        return 1;
    }

    child = fork();
    if (child < 0) {
        emit_errno("relative fork", errno);
        return 1;
    }
    if (child == 0) {
        char *argv[] = {(char *)"exec-rel-script", (char *)"arg", NULL};
        if (chdir("/tmp") != 0) {
            emit_errno("chdir", errno);
            _exit(122);
        }
        (void)execve("./exec-rel-script", argv, empty_env);
        emit_errno("relative script exec", errno);
        _exit(121);
    }
    if (wait_child(child, "relative-script") != 0) {
        return 1;
    }
    unlink("/tmp/exec-script");
    unlink("/tmp/exec-rel-script");
    unlink("/tmp/exec-rel-interp");
    return 0;
}

static int renamed_fd_child(void)
{
    if (copy_file(SELF, "/tmp/exec-fd-source") != 0) {
        emit_errno("copy fd image", errno);
        return 1;
    }
    char *deny_argv[] = {(char *)"exec-denied", NULL};
    char *empty_env[] = {NULL};
    if (chmod("/tmp/exec-fd-source", 0644) != 0 ||
        execve("/tmp/exec-fd-source", deny_argv, empty_env) != -1 || errno != EACCES ||
        chmod("/tmp/exec-fd-source", 0755) != 0) {
        emit_errno("ELF execute permission", errno);
        return 1;
    }
    int fd = open("/tmp/exec-fd-source", O_RDONLY);
    if (fd < 0) {
        emit_errno("open fd image", errno);
        return 1;
    }
    char scratch[32];
    if (read(fd, scratch, sizeof(scratch)) != (ssize_t)sizeof(scratch)) {
        emit_errno("advance fd cursor", errno);
        return 1;
    }
    if (rename("/tmp/exec-fd-source", "/tmp/exec-fd-renamed") != 0) {
        emit_errno("rename fd image", errno);
        return 1;
    }
    if (unlink("/tmp/exec-fd-renamed") != 0) {
        emit_errno("unlink renamed image", errno);
        return 1;
    }
    pid_t child = fork();
    if (child < 0) {
        emit_errno("fd fork", errno);
        return 1;
    }
    if (child == 0) {
        char fd_text[32];
        snprintf(fd_text, sizeof(fd_text), "%d", fd);
        char *argv[] = {
            (char *)"exec-file",
            (char *)"fd-child",
            fd_text,
            (char *)"32",
            NULL,
        };
        char *envp[] = {NULL};
        (void)fexecve(fd, argv, envp);
        emit_errno("fexecve renamed", errno);
        _exit(123);
    }
    close(fd);
    return wait_child(child, "renamed-fd");
}

static int large_pie_child(void)
{
    pid_t child = fork();
    if (child < 0) {
        emit_errno("large fork", errno);
        return 1;
    }
    if (child == 0) {
        char *argv[] = {(char *)"exec-file-large", (char *)"arg", NULL};
        char *envp[] = {(char *)"EXEC_FILE_TOKEN=pie", NULL};
        (void)execve(LARGE, argv, envp);
        emit_errno("large pie exec", errno);
        _exit(124);
    }
    return wait_child(child, "large-pie");
}

static int run_parent(void)
{
    emit_line("start");
    if (failure_rows() != 0) {
        return 1;
    }
    struct sigaction action;
    memset(&action, 0, sizeof(action));
    action.sa_handler = handler;
    if (sigaction(SIGUSR1, &action, NULL) != 0) {
        emit_errno("sigaction", errno);
        return 1;
    }
    if (pathname_child() != 0 || script_rows() != 0 || renamed_fd_child() != 0 ||
        large_pie_child() != 0) {
        return 1;
    }
    emit_line("done");
    return 0;
}

int main(int argc, char **argv)
{
    int status;
    if (argc > 1 && (strcmp(argv[1], "script-opt") == 0 ||
                     strcmp(argv[1], "script-rel-opt") == 0)) {
        status = script_mode(argc, argv);
    } else if (argc > 1 && strcmp(argv[1], "pathname-child") == 0) {
        status = pathname_mode(argc, argv);
    } else if (argc > 1 && strcmp(argv[1], "fd-child") == 0) {
        status = fd_mode(argc, argv);
    } else if (argc > 1 && strcmp(argv[1], "pressure-child") == 0) {
        emit_line("FAIL pressure exec succeeded");
        status = 1;
    } else if (argc > 1 && strcmp(argv[1], "pressure-retry") == 0) {
#if E06_TRACE
        if (raw_syscall1(0x92, 1)) return 1;
        /* raven_dtrace_core::ring::Record: syscall, probe and pid at
         * offsets 48, 58 and 60. Require the committing raw PROC_EXEC. */
        unsigned char record[136];
        unsigned execs = 0;
        long count;
        while ((count = raw_syscall2(0x93, (uintptr_t)record, 1)) == 1) {
            uint32_t number, pid;
            uint16_t probe;
            memcpy(&number, record + 48, sizeof(number));
            memcpy(&probe, record + 58, sizeof(probe));
            memcpy(&pid, record + 60, sizeof(pid));
            if (probe == 1 && number == 0x6a && pid == (uint32_t)getpid()) ++execs;
        }
        if (count != 0 || execs != 1 || raw_syscall3(0x96, 0, 0, 0)) {
            char failure[100];
            snprintf(failure, sizeof(failure), "FAIL native DTrace count=%ld execs=%u", count, execs);
            emit_line(failure);
            return 1;
        }
        emit_line("native DTrace exec observed");
        if (argc != 3 || raw_syscall2(0x210, 2, (unsigned long)atol(argv[2])) != -EBADF)
            return 1;
        emit_line("signed DTrace session retired");
#endif
        emit_line("pressure retry ok");
        status = 0;
    } else {
        status = run_parent();
    }
    return status;
}

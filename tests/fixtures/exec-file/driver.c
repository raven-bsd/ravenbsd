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
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define SELF "/usr/libexec/libc-test"
#define LARGE "/usr/libexec/libc-child"
#define LOCK_IMAGE "/tmp/exec-lock-target"
#define LOCK_SCRIPT "/tmp/exec-lock-script"
#define AUTH_IMAGE "/tmp/exec-authority"
#define TAIL_PROBE "/usr/libexec/exec-tail-probe"
#define TAIL_IMAGE "/tmp/exec-tail-image"
#define TEST_PAGE 4096UL
#define EXEC_ACCESS (1u << 9)
#define EXEC_FD_RELEASE (UINT64_C(1) << 32)
#define EXEC_FD_UNLOCK (UINT64_C(1) << 33)
#define AUTH_CONTROL ((_Atomic unsigned *)0x66000000UL)

#if defined(__x86_64__)
static long raw_syscall3(long number, unsigned long a0, unsigned long a1, unsigned long a2)
{
    long result;
    __asm__ volatile("syscall" : "=a"(result)
                     : "a"(number), "D"(a0), "S"(a1), "d"(a2)
                     : "rcx", "r11", "memory");
    return result;
}
static long raw_syscall6(long number, unsigned long a0, unsigned long a1,
                         unsigned long a2, unsigned long a3, unsigned long a4,
                         unsigned long a5)
{
    long result;
    register unsigned long r10 __asm__("r10") = a3;
    register unsigned long r8 __asm__("r8") = a4;
    register unsigned long r9 __asm__("r9") = a5;
    __asm__ volatile("syscall" : "=a"(result)
                     : "a"(number), "D"(a0), "S"(a1), "d"(a2), "r"(r10), "r"(r8), "r"(r9)
                     : "rcx", "r11", "memory");
    return result;
}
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
static long open_handle(const char *path, unsigned long flags)
{
    return raw_syscall6(0x61, (uintptr_t)path, strlen(path), flags, 0, 0, 0);
}
#elif defined(__aarch64__)
static long raw_syscall3(long number, unsigned long a0, unsigned long a1, unsigned long a2)
{
    register long x8 __asm__("x8") = number;
    register unsigned long x0 __asm__("x0") = a0;
    register unsigned long x1 __asm__("x1") = a1;
    register unsigned long x2 __asm__("x2") = a2;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory");
    return (long)x0;
}
static long raw_syscall6(long number, unsigned long a0, unsigned long a1,
                         unsigned long a2, unsigned long a3, unsigned long a4,
                         unsigned long a5)
{
    register long x8 __asm__("x8") = number;
    register unsigned long x0 __asm__("x0") = a0;
    register unsigned long x1 __asm__("x1") = a1;
    register unsigned long x2 __asm__("x2") = a2;
    register unsigned long x3 __asm__("x3") = a3;
    register unsigned long x4 __asm__("x4") = a4;
    register unsigned long x5 __asm__("x5") = a5;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5) : "memory");
    return (long)x0;
}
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
static long open_handle(const char *path, unsigned long flags)
{
    return raw_syscall6(0x61, (uintptr_t)path, strlen(path), flags, 0, 0, 0);
}
#else
#error "unsupported architecture"
#endif

static long open_exec_handle(const char *path)
{
    return open_handle(path, 1);
}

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
        ok = argc == 5 && strcmp(argv[0], "/usr/libexec/libc-test") == 0 &&
             strcmp(argv[2], "/tmp/exec-script") == 0 && strcmp(argv[3], "one") == 0 &&
             strcmp(argv[4], "two") == 0;
    } else if (strcmp(argv[1], "script-rel-opt extra") == 0) {
        char cwd[32];
        ok = argc == 4 && strcmp(argv[0], "exec-rel-interp") == 0 &&
             strcmp(argv[2], "./exec-rel-script") == 0 && strcmp(argv[3], "arg") == 0 &&
             getuid() == 1235 && geteuid() == 1235 && getgid() == 1235 &&
             getcwd(cwd, sizeof(cwd)) && strcmp(cwd, "/tmp") == 0;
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
    if (argc != 6) {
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
    int peer = parse_uint(argv[4]);
    int closed = parse_uint(argv[5]);
    char byte = 0;
    int flags = fcntl(STDIN_FILENO, F_GETFL);
    errno = 0;
    if (peer < 0 || closed < 0 || flags < 0 || !(flags & O_NONBLOCK) ||
        fcntl(closed, F_GETFD) != -1 || errno != EBADF ||
        send(peer, "x", 1, 0) != 1 || recv(STDIN_FILENO, &byte, 1, 0) != 1 || byte != 'x') {
        emit_line("FAIL inherited socket descriptor, CLOEXEC or status flags");
        return 1;
    }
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

static int provider_free_inodes(uint64_t *free_inodes)
{
    struct statvfs stat;
    if (statvfs("/tmp", &stat) != 0) return -1;
    *free_inodes = stat.f_ffree;
    return 0;
}

/* The broker and RAMFS may consume final CLOSE asynchronously. An unlinked
 * inode stays allocated until the provider's final open reference is gone. */
static int wait_provider_free(uint64_t expected, uint64_t *observed)
{
    const struct timespec delay = {0, 1000000};
    for (int attempt = 0; attempt < 1000; ++attempt) {
        if (provider_free_inodes(observed) != 0) return -1;
        if (*observed == expected) return 0;
        nanosleep(&delay, NULL);
    }
    errno = EIO;
    return -1;
}

static int fd_is_closed(int fd)
{
    return fcntl(fd, F_GETFD) == -1 && errno == EBADF;
}

static int fd_count_mode(int argc, char **argv)
{
    if (argc != 7) return 1;
    uint64_t baseline = strtoull(argv[2], NULL, 10);
    int discarded = parse_uint(argv[3]), duplicate = parse_uint(argv[4]);
    int mixed = parse_uint(argv[5]), surviving = parse_uint(argv[6]);
    uint64_t committed, released;
    if (baseline < 2 || !fd_is_closed(discarded) || !fd_is_closed(duplicate) ||
        !fd_is_closed(mixed) || fcntl(surviving, F_GETFD) != 0 ||
        wait_provider_free(baseline - 1, &committed) || close(surviving) ||
        wait_provider_free(baseline, &released)) {
        emit_errno("descriptor commit census", errno);
        return 1;
    }
    char line[120];
    snprintf(line, sizeof(line), "provider pins commit=%lu final=%lu",
             (unsigned long)(baseline - committed), (unsigned long)(baseline - released));
    emit_line(line);
    return 0;
}

static int fd_count_rows(void)
{
    const char drop_path[] = "/tmp/exec-count-drop", keep_path[] = "/tmp/exec-count-keep";
    pid_t child = fork();
    if (child < 0) return 1;
    if (child == 0) {
        uint64_t baseline, rollback;
        int image = open(SELF, O_RDONLY);
        if (image < 0 || provider_free_inodes(&baseline) || baseline < 2) {
            emit_errno("descriptor census baseline", errno);
            _exit(1);
        }
        int flags = O_RDONLY | O_CLOEXEC | O_CREAT | O_EXCL;
        int discarded = open(drop_path, flags, 0600);
        int mixed = open(keep_path, flags, 0600);
        int duplicate = fcntl(discarded, F_DUPFD_CLOEXEC, 3);
        int surviving = dup(mixed);
        if (duplicate < 0 || surviving < 0 || unlink(drop_path) || unlink(keep_path)) {
            emit_errno("prepare unlinked descriptor pairs", errno);
            _exit(1);
        }
        char values[5][24];
        snprintf(values[0], sizeof(values[0]), "%lu", (unsigned long)baseline);
        snprintf(values[1], sizeof(values[1]), "%d", discarded);
        snprintf(values[2], sizeof(values[2]), "%d", duplicate);
        snprintf(values[3], sizeof(values[3]), "%d", mixed);
        snprintf(values[4], sizeof(values[4]), "%d", surviving);
        char *args[] = {
            (char *)"e06-fail:M", (char *)"fd-count-child",
            values[0], values[1], values[2], values[3], values[4], NULL,
        };
        char *env[] = {NULL};
        if (fexecve(image, args, env) != -1 || errno != ENOMEM ||
            fcntl(discarded, F_GETFD) != FD_CLOEXEC || fcntl(duplicate, F_GETFD) != FD_CLOEXEC ||
            fcntl(mixed, F_GETFD) != FD_CLOEXEC || fcntl(surviving, F_GETFD) != 0 ||
            provider_free_inodes(&rollback) || rollback != baseline - 2) {
            emit_errno("descriptor rollback census", errno);
            _exit(1);
        }
        char line[120];
        snprintf(line, sizeof(line), "provider pins rollback=%lu",
                 (unsigned long)(baseline - rollback));
        emit_line(line);
        args[0] = (char *)"fd-count";
        fexecve(image, args, env);
        emit_errno("descriptor census retry", errno);
        _exit(1);
    }
    return wait_child(child, "descriptor census");
}

static int lock_observed(int fd, int conflict)
{
    struct flock range = { .l_type = F_WRLCK, .l_whence = SEEK_SET };
    return fcntl(fd, F_GETLK, &range) == 0 &&
           range.l_type == (conflict ? F_RDLCK : F_UNLCK);
}

static int lock_mode(int argc, char **argv)
{
    if (argc != 6) return 1;
    int held = parse_uint(argv[2]), discarded = parse_uint(argv[3]);
    int report = parse_uint(argv[4]), proceed = parse_uint(argv[5]);
    char byte;
    if (fcntl(discarded, F_GETFD) != -1 || errno != EBADF ||
        write(report, "x", 1) != 1 || read(proceed, &byte, 1) != 1 ||
        close(held) != 0 || write(report, "c", 1) != 1) {
        emit_errno("exec lock lifetime", errno);
        return 1;
    }
    return 0;
}

static int lock_rows(void)
{
    int report[2], proceed[2];
    if (write_text(LOCK_IMAGE, "not an elf", 0755) ||
        write_text(LOCK_SCRIPT, "#!" LOCK_IMAGE "\n", 0755) ||
        pipe(report) || pipe(proceed)) return 1;
    pid_t child = fork();
    if (child < 0) return 1;
    if (child == 0) {
        close(report[0]);
        close(proceed[1]);
        int discarded = open(LOCK_IMAGE, O_RDONLY | O_CLOEXEC);
        int held = dup(discarded);
        int other = open(LOCK_SCRIPT, O_RDONLY);
        struct flock range = { .l_type = F_RDLCK, .l_whence = SEEK_SET };
        if (held < 0 || other < 0 || fcntl(held, F_SETLK, &range) ||
            fcntl(other, F_SETLK, &range) || flock(held, LOCK_EX | LOCK_NB)) {
            emit_errno("prepare locks", errno);
            _exit(1);
        }
        char *bad[] = {(char *)"lock-failure", NULL};
        char *env[] = {NULL};
        char byte;
        if (execve(LOCK_IMAGE, bad, env) != -1 || errno != ENOEXEC ||
            write(report[1], "p", 1) != 1 || read(proceed[0], &byte, 1) != 1 ||
            execve(LOCK_SCRIPT, bad, env) != -1 || errno != ENOEXEC ||
            write(report[1], "s", 1) != 1 || read(proceed[0], &byte, 1) != 1 ||
            fexecve(held, bad, env) != -1 || errno != ENOEXEC ||
            write(report[1], "f", 1) != 1 || read(proceed[0], &byte, 1) != 1) {
            emit_errno("failed exec locks", errno);
            _exit(1);
        }
        char fd[4][24];
        snprintf(fd[0], sizeof(fd[0]), "%d", held);
        snprintf(fd[1], sizeof(fd[1]), "%d", discarded);
        snprintf(fd[2], sizeof(fd[2]), "%d", report[1]);
        snprintf(fd[3], sizeof(fd[3]), "%d", proceed[0]);
        char *argv[] = {(char *)SELF, (char *)"lock-child", fd[0], fd[1], fd[2], fd[3], NULL};
        execve(SELF, argv, env);
        emit_errno("exec with locks", errno);
        _exit(1);
    }
    close(report[1]);
    close(proceed[0]);
    int probe = open(LOCK_IMAGE, O_RDONLY);
    int other = open(LOCK_SCRIPT, O_RDONLY);
    int ok = probe >= 0 && other >= 0;
    char byte;
    for (const char *stage = "psfx"; ok && *stage; ++stage) {
        ok = read(report[0], &byte, 1) == 1 && byte == *stage &&
             lock_observed(probe, *stage != 'x') && lock_observed(other, 1) &&
             flock(probe, LOCK_EX | LOCK_NB) == -1 && errno == EWOULDBLOCK &&
             write(proceed[1], "a", 1) == 1;
    }
    if (ok) {
        ok = read(report[0], &byte, 1) == 1 && byte == 'c' &&
             flock(probe, LOCK_EX | LOCK_NB) == 0;
    }
    close(proceed[1]);
    close(report[0]);
    close(probe);
    close(other);
    int failed = wait_child(child, "record locks");
    unlink(LOCK_IMAGE);
    unlink(LOCK_SCRIPT);
    if (!ok) emit_errno("record lock observer", errno);
    return !ok || failed;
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

/* A valid ELF envelope used by decoder/loader rejection controls. No instructions run. */
static void exec_envelope(unsigned char image[256], unsigned phnum, unsigned flags)
{
    memset(image, 0, 256);
    memcpy(image, "\x7f" "ELF\x02\x01\x01", 7);
    put_u16(image, 16, ET_EXEC);
#if defined(__x86_64__)
    put_u16(image, 18, EM_X86_64);
#else
    put_u16(image, 18, EM_AARCH64);
#endif
    put_u32(image, 20, 1);
    put_u64(image, 24, 0x4000f0);
    put_u64(image, 32, 64);
    put_u16(image, 52, 64);
    put_u16(image, 54, 56);
    put_u16(image, 56, phnum);
    put_u32(image, 64, PT_LOAD);
    put_u32(image, 68, flags);
    put_u64(image, 80, 0x400000);
    put_u64(image, 96, 256);
    put_u64(image, 104, TEST_PAGE);
    put_u64(image, 112, TEST_PAGE);
}

static int expect_exec(const uint64_t *request, int error, const char *label)
{
    long result = raw_syscall1(0x6a, (uintptr_t)request);
    if (result != -error) {
        char failure[160];
        snprintf(failure, sizeof(failure), "FAIL %s returned %ld, wanted %d", label, result, -error);
        emit_line(failure);
        return 1;
    }
    return 0;
}

static int abi_rows(void)
{
    static const char prefix[] = "#!/usr/bin/libc-test\n";
    if (write_text("/tmp/e06-abi-script", prefix, 0755)) return 1;
    long file = open_exec_handle("file:" SELF);
    long script = open_exec_handle("file:/tmp/e06-abi-script");
    long writable = open_handle("file:/tmp/e06-abi-script", 2);
    long memory = raw_syscall2(0x43, TEST_PAGE, 0);
    unsigned char *guard = mmap(NULL, 2 * TEST_PAGE, PROT_READ | PROT_WRITE,
                                MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (file < 0 || script < 0 || writable < 0 || memory < 0 || guard == MAP_FAILED ||
        mprotect(guard + TEST_PAGE, TEST_PAGE, PROT_NONE)) return 1;

    unsigned char image[256];
    exec_envelope(image, 1, PF_R | PF_X);
    const uint64_t args[] = {(uintptr_t)"e06-fail:M"};
    const uint64_t duplicates[] = {(uint64_t)memory, (uint64_t)memory};
    uint64_t request[16] = {
        (uintptr_t)image, sizeof(image), 0, 0, (uintptr_t)args, 1, 0, 0,
        (uintptr_t)duplicates, 2, 0, (uintptr_t)"/tmp", 4,
        (uint64_t)script, (uintptr_t)prefix, sizeof(prefix) - 1,
    };
    /* A script's writable open is only used as a rejected main-image handle. */
    if (expect_exec((uint64_t[]){writable, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2},
                    EBADF, "writable held image") ||
        raw_syscall1(0x50, writable)) return 1;
    for (uint64_t flags = 0; flags <= 7; ++flags) {
        if (flags == 4 || flags == 5) continue;
        size_t bytes = flags & 4 ? 128 : flags & 1 ? 104 : 88;
        uint64_t *exact = (uint64_t *)(guard + TEST_PAGE - bytes);
        request[0] = flags & 2 ? (uint64_t)file : (uintptr_t)image;
        request[1] = flags & 2 ? 0 : sizeof(image);
        request[10] = flags;
        memcpy(exact, request, bytes);
        if (expect_exec(exact, ENOMEM, "exact request reaches commit preparation")) return 1;
    }

    struct bad_word { unsigned word; uint64_t value; int error; };
    const struct bad_word invalid[] = {
        {0, UINT64_MAX, EBADF}, {0, (uint64_t)memory, EBADF}, {1, 1, EINVAL},
        {2, UINT64_MAX, EFAULT}, {3, 4097, ENAMETOOLONG}, {4, UINT64_MAX, EFAULT},
        {5, 4097, E2BIG}, {7, 4097, E2BIG}, {8, UINT64_MAX, EFAULT}, {9, 65537, EINVAL},
        {10, 0x10, EINVAL}, {10, 4, EINVAL}, {11, UINT64_MAX, EFAULT}, {12, 4097, ENAMETOOLONG},
        {11, (uintptr_t)"tmp/", EINVAL},
    };
    request[0] = (uint64_t)file;
    request[1] = 0;
    request[3] = 1;
    request[2] = (uintptr_t)"x";
    request[10] = 3;
    for (size_t i = 0; i < sizeof(invalid) / sizeof(*invalid); ++i) {
        unsigned word = invalid[i].word;
        uint64_t saved = request[word];
        request[word] = invalid[i].value;
        if (expect_exec(request, invalid[i].error, "invalid request word")) return 1;
        request[word] = saved;
    }
    request[6] = UINT64_MAX;
    request[7] = 1;
    if (expect_exec(request, EFAULT, "bad environment pointer")) return 1;
    request[6] = 0;
    request[7] = 0;

    uint64_t legacy[11] = {(uintptr_t)image, 0};
    if (expect_exec(legacy, EINVAL, "empty legacy image")) return 1;
    legacy[1] = 16 * 1024 * 1024 + 1;
    if (expect_exec(legacy, EFBIG, "oversized legacy image")) return 1;
    legacy[0] = UINT64_MAX;
    legacy[1] = sizeof(image);
    if (expect_exec(legacy, EFAULT, "bad legacy image pointer")) return 1;

    char *limit_string = malloc(64 * 1024 + 1);
    if (limit_string == NULL) return 1;
    memset(limit_string, 'x', 64 * 1024);
    limit_string[64 * 1024] = '\0';
    const uint64_t limit_args[] = {(uintptr_t)limit_string, (uintptr_t)limit_string};
    request[4] = (uintptr_t)limit_args;
    if (expect_exec(request, E2BIG, "oversized argument string")) {
        free(limit_string);
        return 1;
    }
    limit_string[64 * 1024 - 1] = '\0';
    request[5] = 2;
    request[6] = (uintptr_t)limit_args;
    request[7] = 1;
    int oversized = expect_exec(request, E2BIG, "combined argv and envp limit");
    free(limit_string);
    if (oversized) return 1;
    request[4] = (uintptr_t)args;
    request[5] = 1;
    request[6] = 0;
    request[7] = 0;

    uint64_t *short_base = (uint64_t *)(guard + TEST_PAGE - 88);
    uint64_t *short_script = (uint64_t *)(guard + TEST_PAGE - 120);
    memcpy(short_base, request, 88);
    if (expect_exec(short_base, EFAULT, "truncated cwd")) return 1;
    short_base[10] = 0x11;
    if (expect_exec(short_base, EINVAL, "unknown flags at guard page")) return 1;
    request[10] = 6;
    memcpy(short_script, request, 120);
    if (expect_exec(short_script, EFAULT, "truncated script") ||
        expect_exec((uint64_t *)(uintptr_t)UINT64_MAX, EFAULT, "bad request pointer")) return 1;
    request[15] = 4097;
    if (expect_exec(request, EINVAL, "oversized script prefix")) return 1;
    request[15] = 2;
    if (expect_exec(request, EINVAL, "undersized script prefix")) return 1;
    request[15] = sizeof(prefix) - 1;
    request[13] = UINT64_MAX;
    if (expect_exec(request, EBADF, "stale script handle")) return 1;
    request[13] = (uint64_t)script;
    request[14] = UINT64_MAX;
    if (expect_exec(request, EFAULT, "bad script prefix pointer")) return 1;
    request[10] = 2;
    const uint64_t untagged = (uint64_t)memory, malformed = UINT64_C(1) << 34, stale = UINT32_MAX;
    request[9] = 1;
    request[8] = (uintptr_t)&malformed;
    if (expect_exec(request, EINVAL, "wide legacy close word")) return 1;
    request[8] = (uintptr_t)&stale;
    if (expect_exec(request, EBADF, "stale close handle")) return 1;
    request[10] = 0xa;
    request[8] = (uintptr_t)&untagged;
    if (expect_exec(request, EINVAL, "missing descriptor action")) return 1;
    request[8] = (uintptr_t)&malformed;
    if (expect_exec(request, EINVAL, "unknown descriptor action")) return 1;
    if (raw_syscall1(0x50, memory) || raw_syscall1(0x50, file) || raw_syscall1(0x50, script) ||
        unlink("/tmp/e06-abi-script") || munmap(guard, 2 * TEST_PAGE)) return 1;
    emit_line("exact exec ABI and rejected records ok");
    return 0;
}

static int abi_close_alias_rows(void)
{
    pid_t child = fork();
    if (child < 0) return 1;
    if (child == 0) {
        long image = open_exec_handle("file:" SELF);
        long dropped = raw_syscall2(0x43, TEST_PAGE, 0);
        long kept = open_exec_handle("file:" SELF);
        if (image < 0 || dropped < 0 || kept < 0) {
            emit_line("FAIL prepare native close-list aliases");
            _exit(1);
        }
        char names[3][16];
        snprintf(names[0], sizeof(names[0]), "%lu", (unsigned long)dropped);
        snprintf(names[1], sizeof(names[1]), "%lu", (unsigned long)kept);
        snprintf(names[2], sizeof(names[2]), "%lu", (unsigned long)image);
        const char *args[] = {"exec-file", "native-close-alias-child", names[0], names[1], names[2]};
        const uint64_t actions[] = {
            EXEC_FD_RELEASE | (uint64_t)dropped,
            EXEC_FD_UNLOCK | (uint64_t)kept,
            EXEC_FD_RELEASE | (uint64_t)image,
            EXEC_FD_RELEASE | (uint64_t)dropped,
            EXEC_FD_UNLOCK | (uint64_t)kept,
        };
        const uint64_t request[11] = {
            (uint64_t)image, 0, (uintptr_t)SELF, sizeof(SELF) - 1,
            (uintptr_t)args, sizeof(args) / sizeof(*args), 0, 0,
            (uintptr_t)actions, sizeof(actions) / sizeof(*actions), 0xa,
        };
        emit_errno("native close-list exec", (int)-raw_syscall1(0x6a, (uintptr_t)request));
        _exit(1);
    }
    return wait_child(child, "native close-list aliases");
}

static int interpreter_rows(void)
{
    const struct control { const char *path; int error; } cases[] = {
        {"libexec/ld-elf.so.1", ENOEXEC},
        {"/tmp/e06-untrusted-interpreter", ENOENT},
        {"/etc/libc-test.txt", ENOEXEC},
        {TAIL_PROBE, ENOEXEC},
        {LARGE, EFBIG},
    };
    if (copy_file(SELF, "/tmp/e06-untrusted-interpreter")) return 1;
    for (size_t i = 0; i < sizeof(cases) / sizeof(*cases); ++i) {
        unsigned char image[256];
        exec_envelope(image, 2, PF_R | PF_X);
        put_u32(image, 120, PT_INTERP);
        put_u64(image, 128, 176);
        size_t len = strlen(cases[i].path) + 1;
        put_u64(image, 152, len);
        memcpy(image + 176, cases[i].path, len);
        uint64_t request[11] = {(uintptr_t)image, sizeof(image)};
        if (expect_exec(request, cases[i].error, "legacy PT_INTERP policy")) return 1;
        int out = open("/tmp/e06-interpreter-image", O_CREAT | O_TRUNC | O_WRONLY, 0755);
        if (out < 0 || write_all(out, (const char *)image, sizeof(image)) || close(out)) return 1;
        long file = open_exec_handle("file:/tmp/e06-interpreter-image");
        request[0] = file;
        request[1] = 0;
        request[10] = 2;
        if (file < 0 || expect_exec(request, cases[i].error, "held PT_INTERP policy") ||
            raw_syscall1(0x50, file) || unlink("/tmp/e06-interpreter-image")) return 1;
    }
    if (unlink("/tmp/e06-untrusted-interpreter")) return 1;
    unsigned char image[256];
    exec_envelope(image, 1, PF_R | PF_W | PF_X);
    uint64_t request[11] = {(uintptr_t)image, sizeof(image)};
    if (expect_exec(request, ENOEXEC, "writable executable segment")) return 1;
    emit_line("trusted interpreter and W^X controls ok");
    return 0;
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

/* Break inherited stack COW before exhausting frames: returning to a still-COW
 * stack page under pressure would fail the fault instead of probing exec. */
__attribute__((noinline)) static unsigned touch_pressure_stack(unsigned depth)
{
    volatile unsigned char page[TEST_PAGE];
    for (size_t i = 0; i < sizeof(page); i += 64) {
        page[i] = (unsigned char)(depth + i);
    }
    unsigned value = page[0] + page[TEST_PAGE - 64];
    return depth == 0 ? value : value + touch_pressure_stack(depth - 1);
}

static int pressure_failure(void)
{
    enum { MAX_HANDLES = 256 };
    if (touch_pressure_stack(12) == 0) return 1;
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
    // libc may exhaust memory before submitting PROC_EXEC. Exercise the
    // kernel at the same pressure with the handle acquired before exhaustion.
    uint64_t pressure_request[] = {
        (uint64_t)image, 0, (uintptr_t)SELF, sizeof(SELF) - 1,
        (uintptr_t)argv_pressure, 2, 0, 0, 0, 0, 2,
    };
    if (expect_exec(pressure_request, ENOMEM, "pressure held exec")) return 1;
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
        write_text("/tmp/exec-inner", "#!/usr/libexec/libc-test script-opt\n", 0755) != 0 ||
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
    if (write_text("/tmp/exec-script", "#!/usr/libexec/libc-test script-opt\n", 0755) != 0 ||
        write_text("/tmp/exec-rel-script", "#!exec-rel-interp script-rel-opt extra \t\n", 0755) != 0 ||
        copy_file(SELF, "/tmp/exec-rel-interp") != 0) {
        emit_errno("write script fixtures", errno);
        return 1;
    }
    char *empty_env[] = {NULL};
    char *deny_argv[] = {(char *)"exec-denied", NULL};
    int script_fd = open("/tmp/exec-script", O_RDONLY);
    if (script_fd < 0 || fexecve(script_fd, deny_argv, empty_env) != -1 || errno != ENOEXEC ||
        close(script_fd) != 0) {
        emit_errno("held script must not retry by pathname", errno);
        return 1;
    }
    if (write_text("/tmp/exec-script-denied", "#!/usr/libexec/libc-test script-opt\n", 0644) != 0 ||
        execve("/tmp/exec-script-denied", deny_argv, empty_env) != -1 || errno != EACCES ||
        unlink("/tmp/exec-script-denied") != 0) {
        emit_errno("script execute permission", errno);
        return 1;
    }
    if (write_text("/tmp/exec-script-denied", "#!  \n", 0755) ||
        execve("/tmp/exec-script-denied", deny_argv, empty_env) != -1 || errno != ENOEXEC ||
        write_text("/tmp/exec-script-denied", "#!/tmp/missing-exec-interpreter\n", 0755) ||
        execve("/tmp/exec-script-denied", deny_argv, empty_env) != -1 || errno != ENOENT ||
        unlink("/tmp/exec-script-denied")) {
        emit_errno("malformed or missing script interpreter", errno);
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
        if (chdir("/tmp") || setgid(1235) || setuid(1235)) {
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
    child = fork();
    if (child < 0) {
        return 1;
    }
    if (child == 0) {
        char *argv[] = {(char *)"exec-rel-interp", (char *)"relative-elf-child", NULL};
        if (chdir("/tmp") || setgid(1235) || setuid(1235)) {
            emit_errno("relative ELF credentials or cwd", errno);
            _exit(1);
        }
        execve("./exec-rel-interp", argv, empty_env);
        emit_errno("relative ELF exec", errno);
        _exit(1);
    }
    if (wait_child(child, "non-root relative ELF") != 0) {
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
        int pair[2];
        if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0, pair) != 0 ||
            dup2(pair[0], STDIN_FILENO) != STDIN_FILENO || fcntl(pair[1], F_SETFD, 0) != 0) {
            emit_errno("prepare inherited socket", errno);
            _exit(122);
        }
        char fd_text[32], peer_text[32], closed_text[32];
        snprintf(fd_text, sizeof(fd_text), "%d", fd);
        snprintf(peer_text, sizeof(peer_text), "%d", pair[1]);
        snprintf(closed_text, sizeof(closed_text), "%d", pair[0]);
        char *argv[] = {
            (char *)"exec-file",
            (char *)"fd-child",
            fd_text,
            (char *)"32",
            peer_text,
            closed_text,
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

static int mount_policy(const char *path, uint32_t policy)
{
    unsigned char request[64] = {0};
    const char scheme[] = "ramfs:";
    size_t path_len = strlen(path), scheme_len = sizeof(scheme) - 1;
    put_u16(request, 0, 1);  /* protocol version */
    put_u16(request, 2, 10); /* MOUNT */
    put_u32(request, 8, policy);
    put_u16(request, 16, (uint16_t)path_len);
    memcpy(request + 18, path, path_len);
    put_u16(request, 18 + path_len, (uint16_t)scheme_len);
    memcpy(request + 20 + path_len, scheme, scheme_len);
    long root = open_exec_handle("file:/");
    int32_t status = -EIO;
    if (root < 0) return 1;
    long result = raw_syscall6(0x67, root, (uintptr_t)request, 20 + path_len + scheme_len,
                               (uintptr_t)&status, sizeof(status), 0);
    return raw_syscall1(0x50, root) != 0 || result != sizeof(status) || status != 0;
}

#if E06_AUTH_TEST
struct authority_change {
    long file;
    int revoke;
    long result;
};

static void *change_authority(void *argument)
{
    struct authority_change *change = argument;
    const struct timespec delay = {0, 1000000};
    for (int attempt = 0; attempt < 1000 && !AUTH_CONTROL[0]; ++attempt)
        nanosleep(&delay, NULL);
    if (AUTH_CONTROL[0]) {
        change->result = change->revoke
            ? raw_syscall2(0x53, change->file, 1)
            : chmod(AUTH_IMAGE, 0644);
    }
    AUTH_CONTROL[1] = 1;
    return NULL;
}

static int final_authority(void)
{
    long memory = raw_syscall2(0x43, 4096, 0);
    if (memory < 0 ||
        raw_syscall6(0x40, 0, memory, 0, (uintptr_t)AUTH_CONTROL, 4096, 0x303) !=
            (long)AUTH_CONTROL) return 1;
    for (int revoke = 0; revoke <= 1; ++revoke) {
        AUTH_CONTROL[0] = AUTH_CONTROL[1] = 0;
        long file = open_exec_handle("file:" AUTH_IMAGE);
        struct authority_change change = { file, revoke, -1 };
        pthread_t sibling;
        if (file < 0 || pthread_create(&sibling, NULL, change_authority, &change)) return 1;
        const char *args[] = { "exit-first", "authority-child" };
        uint64_t request[] = {
            (uint64_t)file, 0, (uintptr_t)AUTH_IMAGE, sizeof(AUTH_IMAGE) - 1,
            (uintptr_t)args, 2, 0, 0, (uintptr_t)&file, 1, 2,
        };
        long result = raw_syscall1(0x6a, (uintptr_t)request);
        if (pthread_join(sibling, NULL) || change.result || !AUTH_CONTROL[0] ||
            result != (revoke ? -EBADF : -ESTALE) || raw_syscall1(0x50, file) ||
            chmod(AUTH_IMAGE, 0755)) {
            emit_errno(revoke ? "final rights check" : "final metadata check", (int)-result);
            return 1;
        }
    }
    if (raw_syscall3(0x41, 0, (uintptr_t)AUTH_CONTROL, 4096) ||
        raw_syscall1(0x50, memory)) return 1;
    int writer = open(AUTH_IMAGE, O_WRONLY);
    if (writer < 0 || close(writer)) {
        emit_errno("writer after authority rollback", errno);
        return 1;
    }
    emit_line("final authority rejects chmod and rights reduction");
    return 0;
}
#endif

static int authority_rows(void)
{
    const char noexec[] = "/exec-noexec/exec-authority";
    const char nosuid[] = "/exec-nosuid/exec-authority";
    char *args[] = {(char *)"exec-authority", (char *)"authority-child", NULL};
    char *env[] = {NULL};
    if (copy_file(SELF, AUTH_IMAGE)
#if E06_AUTH_TEST
        || final_authority()
#endif
        || mount_policy("/exec-noexec", 1) ||
        mount_policy("/exec-nosuid", 2)) {
        emit_errno("prepare exec mount policy", errno);
        return 1;
    }
    int held = open(AUTH_IMAGE, O_RDONLY);
    int blocked = open(noexec, O_RDONLY);
    if (held < 0 || blocked < 0 ||
        fexecve(blocked, args, env) != -1 || errno != EACCES ||
        execve(noexec, args, env) != -1 || errno != EACCES ||
        chmod(AUTH_IMAGE, 0644) || fexecve(held, args, env) != -1 || errno != EACCES ||
        close(held) || close(blocked) ||
        chown(AUTH_IMAGE, 0, 1234) || chmod(AUTH_IMAGE, 04010)) {
        emit_errno("held authority and noexec", errno);
        return 1;
    }

    pid_t child = fork();
    if (child < 0) return 1;
    if (child == 0) {
        gid_t group = 1234;
        if (setgroups(1, &group) || setgid(1235) || setuid(1235)) {
            emit_errno("execute-only credentials", errno);
            _exit(1);
        }
        char byte;
        long handle = open_handle("file:/exec-nosuid/exec-authority", EXEC_ACCESS);
        if (handle < 0 ||
            raw_syscall3(0x62, handle, (uintptr_t)&byte, 1) != -EACCES ||
            raw_syscall6(0x6b, handle, (uintptr_t)&byte, 1, 0, 0, 0) != -EACCES ||
            raw_syscall1(0x50, handle) != 0 ||
            open(nosuid, O_RDONLY) != -1 || errno != EACCES) {
            emit_errno("execute-only data rights", handle < 0 ? (int)-handle : errno);
            _exit(1);
        }
        execve(nosuid, args, env);
        emit_errno("execute-only exec", errno);
        _exit(1);
    }
    return wait_child(child, "execute-only and mount policy");
}

static size_t tail_entry_distance(const unsigned char *image, size_t length)
{
    const Elf64_Ehdr *header = (const Elf64_Ehdr *)image;
    if (length < sizeof(*header) || memcmp(header->e_ident, ELFMAG, SELFMAG) != 0 ||
        header->e_type != ET_DYN || header->e_phentsize != sizeof(Elf64_Phdr) ||
        header->e_phoff < sizeof(*header) || header->e_phoff > length ||
        header->e_phoff % _Alignof(Elf64_Phdr) != 0 ||
        header->e_phnum > (length - header->e_phoff) / sizeof(Elf64_Phdr)) {
        return 0;
    }
    const Elf64_Phdr *headers = (const Elf64_Phdr *)(image + header->e_phoff);
    const Elf64_Phdr *text = NULL;
    for (size_t i = 0; i < header->e_phnum; ++i) {
        if (headers[i].p_type == PT_LOAD && (headers[i].p_flags & PF_X)) {
            if (text != NULL) {
                return 0;
            }
            text = &headers[i];
        }
    }
    if (text == NULL || text->p_flags != (PF_R | PF_X) ||
        text->p_filesz == 0 || text->p_memsz != text->p_filesz ||
        text->p_offset > length || text->p_filesz > length - text->p_offset ||
        header->e_entry < text->p_vaddr || header->e_entry - text->p_vaddr >= text->p_filesz) {
        return 0;
    }

    /* The segment may start inside a page. Its file bytes must end in that same page. */
    const size_t in_page = text->p_vaddr % TEST_PAGE;
    if (text->p_offset % TEST_PAGE != in_page || text->p_filesz >= TEST_PAGE - in_page) {
        return 0;
    }
    const size_t file_end = text->p_offset + text->p_filesz;
    size_t suffix = TEST_PAGE - in_page - text->p_filesz;
    if (suffix > length - file_end) {
        suffix = length - file_end;
    }
    for (size_t i = 0; i < suffix; ++i) {
        /* At least one real file byte must make a whole-page copy observable. */
        if (image[file_end + i] != 0) {
            return text->p_filesz - (header->e_entry - text->p_vaddr);
        }
    }
    return 0;
}

static size_t stage_tail_pie(void)
{
    int input = open(TAIL_PROBE, O_RDONLY);
    if (input < 0) {
        return 0;
    }
    struct stat stat;
    if (fstat(input, &stat) != 0 || stat.st_size <= 0 || stat.st_size > 2 * 1024 * 1024) {
        close(input);
        return 0;
    }
    const size_t length = (size_t)stat.st_size;
    unsigned char *image = malloc(length);
    if (image == NULL) {
        close(input);
        return 0;
    }
    size_t read_bytes = 0;
    while (read_bytes < length) {
        ssize_t count = read(input, image + read_bytes, length - read_bytes);
        if (count <= 0) {
            break;
        }
        read_bytes += (size_t)count;
    }
    const size_t distance = close(input) == 0 && read_bytes == length
                            ? tail_entry_distance(image, length) : 0;
    if (distance == 0) {
        free(image);
        return 0;
    }
    int file = open(TAIL_IMAGE, O_WRONLY | O_CREAT | O_TRUNC, 0755);
    if (file < 0) {
        free(image);
        return 0;
    }
    const int written = write_all(file, (const char *)image, length);
    free(image);
    if (close(file) != 0 || written != 0) {
        (void)unlink(TAIL_IMAGE);
        return 0;
    }
    return distance;
}

struct tail_process {
    pid_t pid;
    int control;
    int descendant;
};

static int tail_send(int control, char command)
{
    return send(control, &command, 1, MSG_NOSIGNAL) == 1;
}

static int tail_reply(int control, char expected)
{
    char reply;
    return read(control, &reply, 1) == 1 && reply == expected;
}

static int tail_pair(int ends[2])
{
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, ends) != 0) {
        return 0;
    }
    /* A later overlapping image must not keep this controller's end alive. */
    if (fcntl(ends[0], F_SETFD, FD_CLOEXEC) != 0) {
        close(ends[0]);
        close(ends[1]);
        return 0;
    }
    return 1;
}

static int start_tail(struct tail_process *process, size_t distance, int with_descendant)
{
    int control[2];
    int descendant[2] = {-1, -1};
    if (!tail_pair(control)) {
        return 0;
    }
    if (with_descendant && !tail_pair(descendant)) {
        close(control[0]);
        close(control[1]);
        return 0;
    }
    const pid_t pid = fork();
    if (pid == 0) {
        close(control[0]);
        if (with_descendant) {
            close(descendant[0]);
        }
        char boundary[16], control_fd[16], descendant_fd[16];
        snprintf(boundary, sizeof(boundary), "%zu", distance);
        snprintf(control_fd, sizeof(control_fd), "%d", control[1]);
        snprintf(descendant_fd, sizeof(descendant_fd), "%d", descendant[1]);
        char *argv[] = {(char *)TAIL_IMAGE, boundary, control_fd, descendant_fd, NULL};
        char *envp[] = {NULL};
        execve(TAIL_IMAGE, argv, envp);
        emit_errno("tail PIE exec", errno);
        _exit(1);
    }
    close(control[1]);
    if (with_descendant) {
        close(descendant[1]);
    }
    if (pid < 0) {
        close(control[0]);
        if (with_descendant) {
            close(descendant[0]);
        }
        return 0;
    }
    *process = (struct tail_process){pid, control[0], descendant[0]};
    return tail_reply(process->control, 'r');
}

static int reap_tail(struct tail_process *process)
{
    if (process->pid == 0) {
        return 1;
    }
    close(process->control);
    if (process->descendant >= 0) {
        close(process->descendant);
    }
    int status;
    pid_t waited = waitpid(process->pid, &status, 0);
    pid_t expected = process->pid;
    process->pid = 0;
    return waited == expected && WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

static int tail_writer(int busy)
{
    const int writer = open(TAIL_IMAGE, O_WRONLY);
    if (writer < 0) {
        return busy && errno == ETXTBSY;
    }
    return close(writer) == 0 && !busy;
}

static int tail_pie_child(void)
{
    const size_t distance = stage_tail_pie();
    if (distance == 0) {
        emit_line("FAIL expected one copied RX tail with nonzero file bytes beyond it");
        return 1;
    }
    struct tail_process owner = {0}, overlap = {0};
    const char *failure = "initial executable tail";
    if (!tail_writer(0) || !start_tail(&owner, distance, 1) || !tail_writer(1)) {
        goto done;
    }
    emit_line("executable tail geometry and zero fill ok");

    failure = "overlapping executable tails";
    if (!start_tail(&overlap, distance, 0) || !tail_writer(1) ||
        !tail_send(overlap.control, 'e') || !reap_tail(&overlap) || !tail_writer(1)) {
        goto done;
    }

    failure = "inherited tail and failed exec replacement";
    if (!tail_send(owner.control, 'f') || !tail_reply(owner.descendant, 'f') ||
        !tail_send(owner.control, 'u') || !tail_reply(owner.control, 'u') || !tail_writer(1) ||
        !tail_send(owner.descendant, 'b') || !tail_reply(owner.descendant, 'b') || !tail_writer(1)) {
        goto done;
    }
    emit_line("executable tail fork and rollback ok");

    /* Keep a fresh overlapping image alive while the original image and its
     * fork clone release their tails. Its hold must remain until its own exit. */
    failure = "writer readmission after fork release";
    if (!start_tail(&overlap, distance, 0) || !tail_writer(1) ||
        !tail_send(owner.descendant, 'u') || !tail_reply(owner.descendant, 'u') ||
        !tail_writer(1) || !tail_send(owner.descendant, 'e') ||
        !tail_send(owner.control, 'e') || !reap_tail(&owner) || !tail_writer(1) ||
        !tail_send(overlap.control, 'e') || !reap_tail(&overlap) || !tail_writer(0)) {
        goto done;
    }

    failure = "writer readmission after final unmap";
    if (!start_tail(&owner, distance, 0) || !tail_writer(1) ||
        !tail_send(owner.control, 'u') || !tail_reply(owner.control, 'u') || !tail_writer(0) ||
        !tail_send(owner.control, 'e') || !reap_tail(&owner) || !tail_writer(0)) {
        goto done;
    }

    failure = "writer readmission after final exit";
    if (!start_tail(&owner, distance, 0) || !tail_writer(1) ||
        !tail_send(owner.control, 'e') || !reap_tail(&owner) || !tail_writer(0)) {
        goto done;
    }
    failure = NULL;

done:
    (void)reap_tail(&overlap);
    (void)reap_tail(&owner);
    const int removed = unlink(TAIL_IMAGE);
    if (failure != NULL || removed != 0) {
        char line[128];
        snprintf(line, sizeof(line), "FAIL %s", failure != NULL ? failure : "unlink tail PIE");
        emit_line(line);
        return 1;
    }
    emit_line("executable tail final release ok");
    return 0;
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
        if (chdir("/tmp") != 0) {
            emit_errno("large PIE cwd", errno);
            _exit(124);
        }
        (void)execve(LARGE, argv, envp);
        emit_errno("large pie exec", errno);
        _exit(124);
    }
    return wait_child(child, "large-pie");
}

static int run_parent(void)
{
    emit_line("start");
    if (abi_rows() || abi_close_alias_rows() || interpreter_rows() || fd_count_rows() || failure_rows()) {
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
        lock_rows() != 0 || authority_rows() != 0 || tail_pie_child() != 0 ||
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
                     strcmp(argv[1], "script-rel-opt extra") == 0)) {
        status = script_mode(argc, argv);
    } else if (argc > 1 && strcmp(argv[1], "pathname-child") == 0) {
        status = pathname_mode(argc, argv);
    } else if (argc > 1 && strcmp(argv[1], "relative-elf-child") == 0) {
        char cwd[32];
        status = getuid() != 1235 || geteuid() != 1235 || getgid() != 1235 ||
                 getegid() != 1235 || getcwd(cwd, sizeof(cwd)) == NULL || strcmp(cwd, "/tmp") != 0;
    } else if (argc > 1 && strcmp(argv[1], "fd-child") == 0) {
        status = fd_mode(argc, argv);
    } else if (argc > 1 && strcmp(argv[1], "fd-count-child") == 0) {
        status = fd_count_mode(argc, argv);
    } else if (argc == 5 && strcmp(argv[1], "native-close-alias-child") == 0) {
        const int dropped = parse_uint(argv[2]), kept = parse_uint(argv[3]), image = parse_uint(argv[4]);
        status = dropped < 0 || kept < 0 || image < 0 ||
                 raw_syscall1(0x50, dropped) != -EBADF || raw_syscall1(0x50, image) != -EBADF ||
                 raw_syscall1(0x50, kept) != 0;
    } else if (argc > 1 && strcmp(argv[1], "lock-child") == 0) {
        status = lock_mode(argc, argv);
    } else if (argc > 1 && strcmp(argv[1], "authority-child") == 0) {
        status = getuid() != 1235 || geteuid() != 1235 ||
                 getgid() != 1235 || getegid() != 1235;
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

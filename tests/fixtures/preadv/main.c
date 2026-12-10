// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S979 positioned-vectored-I/O fixture: preadv/pwritev on a regular file.
//
// The file rows prove that one logical positional transfer reads or writes at the supplied
// offset, keeps the shared cursor, and scatters/gathers in iovec order. The partial row proves
// a vector stops at EOF with the bytes available. The error rows prove the POSIX negative
// offset (EINVAL) and bad descriptor (EBADF) results, and the empty row proves count 0.

#include <errno.h>
#include <fcntl.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/uio.h>
#include <unistd.h>

/* raven-abi Syscall::DEBUG_WRITE (0x03): debug_write(ptr, len) -> bytes written. */
static long raven_debug_write(const char *bytes, size_t len) {
    register long number asm("rax") = 3;
    register const char *pointer asm("rdi") = bytes;
    register size_t length asm("rsi") = len;
    __asm__ volatile("syscall"
                     : "+r"(number)
                     : "r"(pointer), "r"(length)
                     : "rcx", "r11", "memory");
    return number;
}

static void say(const char *text) {
    (void)raven_debug_write(text, strlen(text));
}

static void say_value(const char *prefix, long value, const char *suffix) {
    char line[160];
    int length = snprintf(line, sizeof(line), "%s%ld%s", prefix, value, suffix);
    if (length > 0) {
        size_t size = (size_t)length;
        if (size >= sizeof(line)) {
            size = sizeof(line) - 1;
        }
        (void)raven_debug_write(line, size);
    }
}

static int fail(const char *what) {
    char line[160];
    int length = snprintf(line, sizeof(line), "preadv: row-error %s errno=%d\n", what, errno);
    if (length > 0) {
        size_t size = (size_t)length;
        if (size >= sizeof(line)) {
            size = sizeof(line) - 1;
        }
        (void)raven_debug_write(line, size);
    }
    return 1;
}

static int positioned_rows(void) {
    struct iovec reader[2];
    struct iovec writer[2];
    char first[3] = {0};
    char second[4] = {0};
    char verify[8] = {0};
    int fd;

    fd = open("/tmp/preadv.txt", O_RDWR | O_CREAT | O_TRUNC, 0666);
    if (fd < 0) {
        return fail("open");
    }
    if (write(fd, "abcdefgh", 8) != 8) {
        return fail("seed");
    }
    if (lseek(fd, 2, SEEK_SET) != 2) {
        return fail("lseek-set");
    }

    reader[0].iov_base = first;
    reader[0].iov_len = sizeof(first);
    reader[1].iov_base = second;
    reader[1].iov_len = sizeof(second);
    if (preadv(fd, reader, 2, 1) != 7) {
        return fail("preadv-count");
    }
    if (memcmp(first, "bcd", 3) != 0 || memcmp(second, "efgh", 4) != 0) {
        return fail("preadv-order");
    }
    if (lseek(fd, 0, SEEK_CUR) != 2) {
        return fail("preadv-cursor");
    }

    writer[0].iov_base = (void *)"UV";
    writer[0].iov_len = 2;
    writer[1].iov_base = (void *)"W";
    writer[1].iov_len = 1;
    if (pwritev(fd, writer, 2, 1) != 3) {
        return fail("pwritev-count");
    }
    if (lseek(fd, 0, SEEK_CUR) != 2) {
        return fail("pwritev-cursor");
    }
    if (pread(fd, verify, sizeof(verify), 0) != (ssize_t)sizeof(verify)) {
        return fail("verify-read");
    }
    if (memcmp(verify, "aUVWefgh", 8) != 0) {
        return fail("pwritev-order");
    }

    errno = 0;
    if (preadv(fd, reader, 2, -1) != -1 || errno != EINVAL) {
        say_value("preadv: negative-offset-errno=", (long)errno, "\n");
        return fail("preadv-negative");
    }
    errno = 0;
    if (pwritev(fd, writer, 2, -1) != -1 || errno != EINVAL) {
        say_value("preadv: negative-write-errno=", (long)errno, "\n");
        return fail("pwritev-negative");
    }
    if (preadv(fd, reader, 0, 0) != 0 || pwritev(fd, writer, 0, 0) != 0) {
        return fail("empty-vector");
    }
    if (close(fd) != 0) {
        return fail("close");
    }
    return 0;
}

static int partial_row(void) {
    struct iovec parts[2];
    char first[4] = {0};
    char second[4] = {0};
    int fd;

    fd = open("/tmp/preadv-partial.txt", O_RDWR | O_CREAT | O_TRUNC, 0666);
    if (fd < 0) {
        return fail("open-partial");
    }
    if (write(fd, "abcde", 5) != 5) {
        return fail("seed-partial");
    }
    parts[0].iov_base = first;
    parts[0].iov_len = sizeof(first);
    parts[1].iov_base = second;
    parts[1].iov_len = sizeof(second);
    if (preadv(fd, parts, 2, 0) != 5) {
        return fail("preadv-partial-count");
    }
    if (memcmp(first, "abcd", 4) != 0 || second[0] != 'e') {
        return fail("preadv-partial-order");
    }
    if (close(fd) != 0) {
        return fail("close-partial");
    }
    return 0;
}

static int bad_descriptor_rows(void) {
    struct iovec reader[1];
    struct iovec writer[1];
    char byte = 0;

    reader[0].iov_base = &byte;
    reader[0].iov_len = sizeof(byte);
    writer[0].iov_base = &byte;
    writer[0].iov_len = sizeof(byte);

    errno = 0;
    if (preadv(-1, reader, 1, 0) != -1 || errno != EBADF) {
        return fail("preadv-ebadf");
    }
    errno = 0;
    if (pwritev(-1, writer, 1, 0) != -1 || errno != EBADF) {
        return fail("pwritev-ebadf");
    }
    return 0;
}

int main(void) {
    int positioned_ok = positioned_rows() == 0;
    int partial_ok = partial_row() == 0;
    int errors_ok = bad_descriptor_rows() == 0;

    say(positioned_ok ? "preadv: positioned=1\n" : "preadv: positioned=0\n");
    say(partial_ok ? "preadv: partial=1\n" : "preadv: partial=0\n");
    say(errors_ok ? "preadv: errors=1\n" : "preadv: errors=0\n");
    if (!positioned_ok || !partial_ok || !errors_ok) {
        // Emitted last: the qtest stops at a forbidden line, so every row must print first.
        say("preadv: fail\n");
        return 1;
    }
    say("preadv: ok\n");
    return 0;
}

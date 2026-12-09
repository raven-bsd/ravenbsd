// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S942 vectored-I/O fixture: one logical readv/writev per vector.
//
// The file rows prove gather/scatter and the partial result. The pipe row proves a
// PIPE_BUF-eligible vector write is one write: with 3000 free bytes in the ring a 4096-byte
// two-iovec write must fail EAGAIN; a scalar per-iovec walk would write the first 3000 bytes and
// return 3000. The socket row proves a record receive is one receive: a six-byte datagram read
// through two three-byte iovecs must return six; a scalar walk would truncate it to three.

#include <errno.h>
#include <fcntl.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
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
    int length = snprintf(line, sizeof(line), "vectored-io: row-error %s errno=%d\n", what, errno);
    if (length > 0) {
        size_t size = (size_t)length;
        if (size >= sizeof(line)) {
            size = sizeof(line) - 1;
        }
        (void)raven_debug_write(line, size);
    }
    return 1;
}

static int file_rows(void) {
    struct iovec write_parts[2];
    struct iovec read_parts[2];
    char first[3] = {0};
    char second[3] = {0};
    char tail[4] = {0};
    char rest[4] = {0};
    int fd;

    write_parts[0].iov_base = (void *)"abc";
    write_parts[0].iov_len = 3;
    write_parts[1].iov_base = (void *)"def";
    write_parts[1].iov_len = 3;

    fd = open("/tmp/vectored-io.txt", O_RDWR | O_CREAT | O_TRUNC, 0666);
    if (fd < 0) {
        return fail("open-write");
    }
    if (writev(fd, write_parts, 2) != 6) {
        return fail("writev");
    }
    if (lseek(fd, 0, SEEK_SET) != 0) {
        return fail("lseek-read");
    }
    read_parts[0].iov_base = first;
    read_parts[0].iov_len = sizeof(first);
    read_parts[1].iov_base = second;
    read_parts[1].iov_len = sizeof(second);
    if (readv(fd, read_parts, 2) != 6) {
        return fail("readv");
    }
    if (memcmp(first, "abc", 3) != 0 || memcmp(second, "def", 3) != 0) {
        return fail("readv-order");
    }
    if (close(fd) != 0) {
        return fail("close-full");
    }

    // A five-byte file read through a 4+4 vector returns five: the first iovec is full and the
    // second carries only the remaining byte.
    fd = open("/tmp/vectored-io-partial.txt", O_RDWR | O_CREAT | O_TRUNC, 0666);
    if (fd < 0) {
        return fail("open-partial");
    }
    if (write(fd, "abcde", 5) != 5) {
        return fail("write-partial");
    }
    if (lseek(fd, 0, SEEK_SET) != 0) {
        return fail("lseek-partial");
    }
    read_parts[0].iov_base = tail;
    read_parts[0].iov_len = sizeof(tail);
    read_parts[1].iov_base = rest;
    read_parts[1].iov_len = sizeof(rest);
    if (readv(fd, read_parts, 2) != 5) {
        return fail("readv-partial-count");
    }
    if (memcmp(tail, "abcd", 4) != 0 || rest[0] != 'e') {
        return fail("readv-partial-order");
    }
    if (close(fd) != 0) {
        return fail("close-partial");
    }

    return 0;
}

static int pipe_row(void) {
    static char fill[64 * 1024];
    static char first[3000];
    static char second[1096];
    struct iovec parts[2];
    char drain[3000];
    ssize_t result;
    int saved;
    int fds[2];

    memset(fill, 0xA5, sizeof(fill));
    memset(first, 0x11, sizeof(first));
    memset(second, 0x22, sizeof(second));

    if (pipe2(fds, O_NONBLOCK) != 0) {
        return fail("pipe2");
    }
    if (write(fds[1], fill, sizeof(fill)) != (ssize_t)sizeof(fill)) {
        return fail("pipe-fill");
    }
    // Freeing exactly 3000 bytes leaves less than the 4096-byte atomic vector.
    if (read(fds[0], drain, sizeof(drain)) != (ssize_t)sizeof(drain)) {
        return fail("pipe-drain");
    }
    parts[0].iov_base = first;
    parts[0].iov_len = sizeof(first);
    parts[1].iov_base = second;
    parts[1].iov_len = sizeof(second);
    errno = 0;
    result = writev(fds[1], parts, 2);
    saved = errno;
    if (close(fds[0]) != 0 || close(fds[1]) != 0) {
        return fail("pipe-close");
    }
    if (result != -1 || saved != EAGAIN) {
        say_value("vectored-io: pipe-result=", (long)result, "\n");
        say_value("vectored-io: pipe-errno=", (long)saved, "\n");
        return fail("pipe-atomic");
    }
    return 0;
}

static int socket_row(void) {
    struct iovec send_parts[1];
    struct iovec recv_parts[2];
    char first[3] = {0};
    char second[3] = {0};
    int pair[2];

    if (socketpair(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0, pair) != 0) {
        return fail("socketpair");
    }
    send_parts[0].iov_base = (void *)"abcdef";
    send_parts[0].iov_len = 6;
    if (writev(pair[1], send_parts, 1) != 6) {
        return fail("socket-writev");
    }
    recv_parts[0].iov_base = first;
    recv_parts[0].iov_len = sizeof(first);
    recv_parts[1].iov_base = second;
    recv_parts[1].iov_len = sizeof(second);
    if (readv(pair[0], recv_parts, 2) != 6) {
        return fail("socket-readv-count");
    }
    if (memcmp(first, "abc", 3) != 0 || memcmp(second, "def", 3) != 0) {
        return fail("socket-readv-order");
    }
    if (close(pair[0]) != 0 || close(pair[1]) != 0) {
        return fail("socket-close");
    }
    return 0;
}

int main(void) {
    int file_ok = file_rows() == 0;
    int pipe_ok = pipe_row() == 0;
    int socket_ok = socket_row() == 0;

    say(file_ok ? "vectored-io: file=1 partial=1\n" : "vectored-io: file=0 partial=0\n");
    say(pipe_ok ? "vectored-io: pipe=1\n" : "vectored-io: pipe=0\n");
    say(socket_ok ? "vectored-io: socket=1\n" : "vectored-io: socket=0\n");
    if (!file_ok || !pipe_ok || !socket_ok) {
        // Emitted last: the qtest stops at a forbidden line, so every row must print first.
        say("vectored-io: fail\n");
        return 1;
    }
    say("vectored-io: ok\n");
    return 0;
}

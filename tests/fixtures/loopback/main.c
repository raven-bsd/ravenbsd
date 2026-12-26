// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// K600-140 guest loopback TCP fixture. One process listens on 127.0.0.1 and a second process in
// the same guest connects, sends a request and reads the echo. This is the minimal shape of the
// rsync daemon/client and socat-to-sshd rows: ravenlibc `socket`/`bind`/`listen`/`connect`/
// `accept` exactly like those C programs, not the `net:` scheme directly.
//
// Round 1 binds the explicit loopback address; round 2 binds the wildcard address, matching the
// sshd listener the socat row talks to. The listener runs in a forked child so the listener fd
// lives in a different process from the client fd, matching the package rows. The parent
// reports the bound endpoint, the client connect result and errno, SO_ERROR and the accepted
// peer.

#include <errno.h>
#include <stdlib.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <netinet/in.h>
#include <poll.h>
#include <fcntl.h>
#include <time.h>
#include <unistd.h>

// raven-abi Syscall::DEBUG_WRITE (0x03): debug_write(ptr, len) -> bytes written.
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

static void say_fields(const char *format, const char *label, long a, long b) {
    char line[256];
    int length = snprintf(line, sizeof(line), format, label, a, b);
    if (length > 0) {
        size_t size = (size_t)length;
        if (size >= sizeof(line)) {
            size = sizeof(line) - 1;
        }
        (void)raven_debug_write(line, size);
    }
}

static int fail(const char *label, const char *what) {
    char line[192];
    int length = snprintf(line, sizeof(line), "loopback: %s: %s errno=%d\n", label, what, errno);
    if (length > 0) {
        size_t size = (size_t)length;
        if (size >= sizeof(line)) {
            size = sizeof(line) - 1;
        }
        (void)raven_debug_write(line, size);
    }
    say("loopback: fail\n");
    return 1;
}

static void format_endpoint(char *out, size_t capacity, const struct sockaddr_in *address) {
    uint32_t host = ntohl(address->sin_addr.s_addr);
    (void)snprintf(
        out,
        capacity,
        "%u.%u.%u.%u:%u",
        (unsigned)((host >> 24) & 0xffu),
        (unsigned)((host >> 16) & 0xffu),
        (unsigned)((host >> 8) & 0xffu),
        (unsigned)(host & 0xffu),
        (unsigned)ntohs(address->sin_port));
}

static int wait_readable(int fd, int timeout_ms, short events) {
    struct pollfd waiting;
    waiting.fd = fd;
    waiting.events = events;
    waiting.revents = 0;
    int ready;
    do {
        ready = poll(&waiting, 1, timeout_ms);
    } while (ready < 0 && errno == EINTR);
    if (ready <= 0) {
        return ready;
    }
    return (waiting.revents & events) != 0;
}

static int read_all(int fd, void *buffer, size_t count) {
    size_t done = 0;
    while (done < count) {
        ssize_t got = read(fd, (unsigned char *)buffer + done, count - done);
        if (got < 0) {
            if (errno == EINTR) {
                continue;
            }
            return -1;
        }
        if (got == 0) {
            break;
        }
        done += (size_t)got;
    }
    return (int)done;
}

static int write_all(int fd, const void *buffer, size_t count) {
    size_t done = 0;
    while (done < count) {
        ssize_t wrote = write(fd, (const unsigned char *)buffer + done, count - done);
        if (wrote < 0) {
            if (errno == EINTR) {
                continue;
            }
            return -1;
        }
        done += (size_t)wrote;
    }
    return (int)done;
}

#define REQUEST "loopback-request"
#define REPLY "loopback-reply"

struct Round {
    const char *label;
    uint32_t bind_address;
    unsigned port;
    int exec_child;
};

static int banner_child(int fd) {
    struct timespec delay;
    struct pollfd waiting;
    ssize_t wrote;

    delay.tv_sec = 0;
    delay.tv_nsec = 500000000L;
    (void)nanosleep(&delay, NULL);
    waiting.fd = fd;
    waiting.events = POLLOUT;
    waiting.revents = 0;
    int ready = poll(&waiting, 1, 2000);
    if (ready <= 0 || (waiting.revents & POLLOUT) == 0) {
        say_fields(
            "banner-child: not writable result=%ld revents=%ld\n",
            "exec",
            (long)ready,
            (long)waiting.revents);
        return 1;
    }
    wrote = write(fd, "BANNER-EXEC\n", 13);
    if (wrote != 13) {
        say_fields(
            "banner-child: write=%ld errno=%ld\n",
            "exec",
            (long)wrote,
            (long)errno);
        return 1;
    }
    say("banner-child: written\n");
    return 0;
}

static int run_listener(const struct Round *round, int ready_fd, int report_fd) {
    struct sockaddr_in address;
    struct sockaddr_in local;
    struct sockaddr_in peer;
    socklen_t local_length = sizeof(local);
    socklen_t peer_length = sizeof(peer);
    char text[64];
    char request[64];
    int listener;
    int connection;
    int reuse = 1;

    listener = socket(AF_INET, SOCK_STREAM, 0);
    if (listener < 0) {
        return fail(round->label, "listener socket");
    }
    (void)setsockopt(listener, SOL_SOCKET, SO_REUSEADDR, &reuse, sizeof(reuse));
    memset(&address, 0, sizeof(address));
    address.sin_family = AF_INET;
    address.sin_port = htons((uint16_t)round->port);
    address.sin_addr.s_addr = htonl(round->bind_address);
    if (bind(listener, (const struct sockaddr *)&address, sizeof(address)) < 0) {
        return fail(round->label, "listener bind");
    }
    if (listen(listener, 5) < 0) {
        return fail(round->label, "listener listen");
    }
    if (getsockname(listener, (struct sockaddr *)&local, &local_length) < 0) {
        return fail(round->label, "listener getsockname");
    }
    format_endpoint(text, sizeof(text), &local);
    {
        char line[192];
        int length = snprintf(line, sizeof(line), "loopback: %s: listen %s\n", round->label, text);
        if (length <= 0 || write_all(ready_fd, line, (size_t)length) != length) {
            return fail(round->label, "listener ready write");
        }
    }
    (void)close(ready_fd);

    if (wait_readable(listener, 5000, POLLIN) != 1) {
        return fail(round->label, "listener poll");
    }
    connection = accept(listener, (struct sockaddr *)&peer, &peer_length);
    if (connection < 0) {
        return fail(round->label, "listener accept");
    }
    format_endpoint(text, sizeof(text), &peer);
    {
        char line[192];
        int length = snprintf(line, sizeof(line), "loopback: %s: accepted %s\n", round->label, text);
        if (length <= 0 || write_all(report_fd, line, (size_t)length) != length) {
            return fail(round->label, "listener report");
        }
    }
    if (round->exec_child) {
        char fdtext[16];
        char *args[4];
        (void)snprintf(fdtext, sizeof(fdtext), "%d", connection);
        args[0] = "/usr/bin/loopback";
        args[1] = "banner-child";
        args[2] = fdtext;
        args[3] = NULL;
        pid_t helper = fork();
        if (helper == 0) {
            (void)execv(args[0], args);
            _exit(127);
        }
        (void)close(connection);
        (void)close(listener);
        {
            char line[128];
            int length = snprintf(
                line, sizeof(line), "loopback: %s: listener done\n", round->label);
            if (length <= 0 || write_all(report_fd, line, (size_t)length) != length) {
                return fail(round->label, "listener done report");
            }
        }
        return 0;
    }
    if (read_all(connection, request, strlen(REQUEST)) != (int)strlen(REQUEST)
        || memcmp(request, REQUEST, strlen(REQUEST)) != 0) {
        return fail(round->label, "listener read");
    }
    {
        struct timespec banner_delay;
        banner_delay.tv_sec = 0;
        banner_delay.tv_nsec = 500000000L;
        (void)nanosleep(&banner_delay, NULL);
    }
    if (write_all(connection, REPLY, strlen(REPLY)) != (int)strlen(REPLY)) {
        return fail(round->label, "listener write");
    }
    (void)close(connection);
    (void)close(listener);
    {
        char line[128];
        int length = snprintf(line, sizeof(line), "loopback: %s: listener done\n", round->label);
        if (length <= 0 || write_all(report_fd, line, (size_t)length) != length) {
            return fail(round->label, "listener done report");
        }
    }
    return 0;
}

static int run_round(const struct Round *round, int settle_ms) {
    struct sockaddr_in target;
    struct sockaddr_in peer;
    socklen_t peer_length = sizeof(peer);
    int ready_pipe[2];
    int report_pipe[2];
    char ready[192];
    char reply[64];
    char report[512];
    int ready_len;
    int report_len;
    pid_t child;
    int client;
    int status = 0;
    int result;
    int error = 0;
    socklen_t error_length = sizeof(error);

    if (pipe(ready_pipe) < 0) {
        return fail(round->label, "pipe");
    }
    if (pipe(report_pipe) < 0) {
        return fail(round->label, "report pipe");
    }
    child = fork();
    if (child < 0) {
        return fail(round->label, "fork");
    }
    if (child == 0) {
        (void)close(ready_pipe[0]);
        (void)close(report_pipe[0]);
        _exit(run_listener(round, ready_pipe[1], report_pipe[1]));
    }
    (void)close(ready_pipe[1]);
    (void)close(report_pipe[1]);
    ready_len = read_all(ready_pipe[0], ready, sizeof(ready) - 1);
    (void)close(ready_pipe[0]);
    if (ready_len <= 0) {
        return fail(round->label, "client ready read");
    }
    ready[ready_len] = '\0';
    (void)raven_debug_write(ready, (size_t)ready_len);
    if (settle_ms > 0) {
        struct timespec pause;
        pause.tv_sec = settle_ms / 1000;
        pause.tv_nsec = (long)(settle_ms % 1000) * 1000000L;
        (void)nanosleep(&pause, NULL);
    }

    client = socket(AF_INET, SOCK_STREAM, 0);
    if (client < 0) {
        return fail(round->label, "client socket");
    }
    errno = 0;
    memset(&target, 0, sizeof(target));
    target.sin_family = AF_INET;
    target.sin_port = htons((uint16_t)round->port);
    target.sin_addr.s_addr = htonl(0x7f000001u);
    result = connect(client, (struct sockaddr *)&target, sizeof(target));
    say_fields(
        "loopback: %s: client connect result=%ld errno=%ld\n",
        round->label,
        (long)result,
        (long)errno);
    if (result < 0) {
        (void)getsockopt(client, SOL_SOCKET, SO_ERROR, &error, &error_length);
        say_fields(
            "loopback: %s: client so_error=%ld length=%ld\n",
            round->label,
            (long)error,
            (long)error_length);
        (void)close(client);
        (void)waitpid(child, &status, 0);
        return fail(round->label, "client connect");
    }
    if (getpeername(client, (struct sockaddr *)&peer, &peer_length) < 0) {
        return fail(round->label, "client getpeername");
    }
    {
        char text[64];
        format_endpoint(text, sizeof(text), &peer);
        char line[192];
        int length = snprintf(line, sizeof(line), "loopback: %s: peer %s\n", round->label, text);
        if (length > 0) {
            (void)raven_debug_write(line, (size_t)length);
        }
    }
    if (!round->exec_child && write_all(client, REQUEST, strlen(REQUEST)) != (int)strlen(REQUEST)) {
        return fail(round->label, "client write");
    }
    {
        struct pollfd waiting;
        waiting.fd = client;
        waiting.events = POLLIN;
        waiting.revents = 0;
        int ready = 0;
        for (int attempt = 0; attempt < 30; attempt++) {
            ready = poll(&waiting, 1, 100);
            if (ready > 0 && (waiting.revents & POLLIN) != 0) {
                break;
            }
        }
        if (ready <= 0 || (waiting.revents & POLLIN) == 0) {
            say_fields(
                "loopback: %s: client poll ready=%ld revents=%ld\n",
                round->label,
                (long)ready,
                (long)waiting.revents);
            return fail(round->label, "client poll");
        }
    }
    if (round->exec_child) {
        if (read_all(client, reply, 13) != 13 || memcmp(reply, "BANNER-EXEC\n", 13) != 0) {
            return fail(round->label, "client exec banner");
        }
    } else if (read_all(client, reply, strlen(REPLY)) != (int)strlen(REPLY)
        || memcmp(reply, REPLY, strlen(REPLY)) != 0) {
        return fail(round->label, "client read");
    }
    (void)close(client);
    if (waitpid(child, &status, 0) < 0) {
        return fail(round->label, "waitpid");
    }
    report_len = read_all(report_pipe[0], report, sizeof(report) - 1);
    (void)close(report_pipe[0]);
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        if (report_len > 0) {
            (void)raven_debug_write(report, (size_t)report_len);
        }
        say_fields(
            "loopback: %s: listener status=%ld exit=%ld\n",
            round->label,
            (long)status,
            (long)WEXITSTATUS(status));
        return fail(round->label, "listener child");
    }
    if (report_len <= 0) {
        return fail(round->label, "listener report read");
    }
    (void)raven_debug_write(report, (size_t)report_len);
    if (round->exec_child) {
        say_fields("loopback: %s: client banner ok\n", round->label, 0, 0);
    } else {
        say_fields("loopback: %s: client reply ok\n", round->label, 0, 0);
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc >= 3 && strcmp(argv[1], "banner-child") == 0) {
        return banner_child(atoi(argv[2]));
    }
    static const struct Round rounds[] = {
        {"explicit", 0x7f000001u, 18730u, 0},
        {"wildcard", 0x00000000u, 22u, 0},
        {"exec", 0x00000000u, 19878u, 1},
    };
    {
        errno = 0;
        int ready = poll(NULL, 0, 1000);
        int poll_errno = errno;
        if (ready == 0 && poll_errno == 0) {
            say("loopback: poll-timeout ok\n");
        } else {
            say("loopback: poll-timeout fail\n");
        }
    }
    {
        struct pollfd idle;
        idle.fd = -1;
        idle.events = 0;
        idle.revents = 0;
        errno = 0;
        int ready = poll(&idle, 1, 0);
        int poll_errno = errno;
        if (ready == 0 && poll_errno == 0 && idle.revents == 0) {
            say("loopback: poll-zero ok\n");
        } else {
            say("loopback: poll-zero fail\n");
        }
    }
    for (size_t index = 0; index < sizeof(rounds) / sizeof(rounds[0]); index++) {
        if (run_round(&rounds[index], index == 0 ? 2000 : 0) != 0) {
            return 1;
        }
    }
    say("loopback: ok\n");
    return 0;
}

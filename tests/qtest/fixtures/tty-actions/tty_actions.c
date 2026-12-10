/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* S1010 LC-40: the public tcsetattr action switch, tcflush selectors, tcflow and tcsendbreak
 * on a real pty slave. FreeBSD lib/libc/gen/termios.c is the donor for the action and selector
 * rules; every unsupported facility must report EOPNOTSUPP rather than ENOSYS. */

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <termios.h>
#include <unistd.h>

static int failures;

static void ok(const char *what) {
    if (!failures)
        printf("tty-actions: %s ok\n", what);
}

static void fail(const char *what, int got) {
    printf("tty-actions: %s FAIL errno=%d\n", what, got);
    failures++;
}

static void nonblock(int fd) {
    int flags = fcntl(fd, F_GETFL, 0);
    if (flags >= 0)
        (void)fcntl(fd, F_SETFL, flags | O_NONBLOCK);
}

static int read_expect(int fd, const char *want, size_t length) {
    char buffer[128];
    size_t total = 0;
    memset(buffer, 0, sizeof(buffer));
    for (int spins = 0; spins < 5000 && total < length; spins++) {
        ssize_t count = read(fd, buffer + total, length - total);
        if (count > 0) {
            total += (size_t)count;
            continue;
        }
        if (count < 0 && (errno == EAGAIN || errno == EINTR)) {
            (void)usleep(1000);
            continue;
        }
        break;
    }
    return total == length && memcmp(buffer, want, length) == 0 ? 0 : -1;
}

static int read_none(int fd) {
    char byte;
    ssize_t count = read(fd, &byte, 1);
    if (count == 0)
        return 0;
    if (count < 0 && (errno == EAGAIN || errno == EINTR))
        return 0;
    return -1;
}

int main(void) {
    printf("tty-actions: start\n");

    int master = posix_openpt(O_RDWR | O_NOCTTY);
    if (master < 0 || grantpt(master) != 0 || unlockpt(master) != 0)
        return 1;
    char *name = ptsname(master);
    if (name == NULL)
        return 1;
    int slave = open(name, O_RDWR | O_NOCTTY);
    if (slave < 0)
        return 1;
    nonblock(master);
    nonblock(slave);

    struct termios raw;
    if (tcgetattr(slave, &raw) != 0)
        return 1;
    cfmakeraw(&raw);
    raw.c_cc[VSTART] = 17;
    raw.c_cc[VSTOP] = 19;
    raw.c_cc[VMIN] = 1;
    raw.c_cc[VTIME] = 0;
    if (tcsetattr(slave, TCSANOW, &raw) != 0) {
        fail("tcsetattr-now", errno);
        return 1;
    }

    if (tcdrain(slave) != 0)
        fail("tcdrain", errno);
    else
        ok("tcdrain");

    errno = 0;
    if (tcflow(slave, TCOOFF) == 0 || errno != EOPNOTSUPP)
        fail("tcooff", errno);
    else
        ok("tcooff-unsupported");
    errno = 0;
    if (tcflow(slave, TCOON) == 0 || errno != EOPNOTSUPP)
        fail("tcoon", errno);
    else
        ok("tcoon-unsupported");

    if (tcflow(slave, TCIOFF) != 0) {
        fail("tcioff", errno);
    } else {
        char stop = (char)raw.c_cc[VSTOP];
        if (read_expect(master, &stop, 1) != 0)
            fail("tcioff-byte", 0);
        else
            ok("tcioff");
    }
    if (tcflow(slave, TCION) != 0) {
        fail("tcion", errno);
    } else {
        char start = (char)raw.c_cc[VSTART];
        if (read_expect(master, &start, 1) != 0)
            fail("tcion-byte", 0);
        else
            ok("tcion");
    }

    errno = 0;
    if (tcsendbreak(slave, 0) == 0 || errno != EOPNOTSUPP)
        fail("tcsendbreak", errno);
    else
        ok("tcsendbreak-unsupported");

    /* TCOFLUSH must not discard output that is already queued for the master. */
    if (write(slave, "out", 3) != 3 || tcflush(slave, TCOFLUSH) != 0) {
        fail("tcoflush-call", errno);
    } else if (read_expect(master, "out", 3) != 0) {
        fail("tcoflush-preserve", 0);
    } else {
        ok("tcoflush");
    }

    /* TCIFLUSH must discard the slave input queue. */
    if (write(master, "in", 2) != 2 || tcflush(slave, TCIFLUSH) != 0) {
        fail("tciflush-call", errno);
    } else if (read_none(slave) != 0) {
        fail("tciflush-discard", 0);
    } else {
        ok("tciflush");
    }

    /* TCIOFLUSH discards both queues. */
    if (write(master, "both", 4) != 4 || tcflush(slave, TCIOFLUSH) != 0) {
        fail("tcioflush-call", errno);
    } else if (read_none(slave) != 0) {
        fail("tcioflush-discard", 0);
    } else {
        ok("tcioflush");
    }

    /* TCSAFLUSH discards pending input before installing the new record. */
    if (write(master, "discard", 7) != 7) {
        fail("tcsflush-write", errno);
    } else {
        struct termios next = raw;
        next.c_cc[VMIN] = 1;
        if (tcsetattr(slave, TCSAFLUSH, &next) != 0)
            fail("tcsflush-call", errno);
        else if (read_none(slave) != 0)
            fail("tcsflush-discard", 0);
        else
            ok("tcsflush");
    }

    /* TCSADRAIN applies the record without discarding queued output. */
    if (write(slave, "keep", 4) != 4) {
        fail("tcsdrain-write", errno);
    } else {
        struct termios next = raw;
        next.c_cc[VMIN] = 1;
        if (tcsetattr(slave, TCSADRAIN, &next) != 0)
            fail("tcsdrain-call", errno);
        else if (read_expect(master, "keep", 4) != 0)
            fail("tcsdrain-preserve", 0);
        else
            ok("tcsdrain");
    }

    errno = 0;
    if (tcsetattr(slave, 3, &raw) == 0 || errno != EINVAL)
        fail("tcsetattr-action", errno);
    else
        ok("tcsetattr-action-invalid");
    errno = 0;
    if (tcflush(slave, 0) == 0 || errno != EINVAL)
        fail("tcflush-queue", errno);
    else
        ok("tcflush-queue-invalid");
    errno = 0;
    if (tcflow(slave, 0) == 0 || errno != EINVAL)
        fail("tcflow-action", errno);
    else
        ok("tcflow-action-invalid");

    close(slave);
    close(master);
    if (failures) {
        printf("tty-actions: FAIL failures=%d\n", failures);
        return 1;
    }
    printf("tty-actions: ok\n");
    return 0;
}

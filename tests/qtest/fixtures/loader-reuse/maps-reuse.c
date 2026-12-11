// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// VF01 maps-reuse target. A private file mapping must not read the file at MAP time: the target
// changes the provider page after the MAP and before the first touch, so a demand fault sees the
// new byte while a prefetch would see the old one. Only pages 2 and 5 are touched. The private
// write must not reach the provider, and a forked child must inherit the same correct bytes.

#include <fcntl.h>
#include <stddef.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 4096UL
#define PAGES 8UL
#define PATH "/tmp/vf01-reuse.bin"

#if defined(__x86_64__)
static long sys2(long nr, long a0, long a1) {
    long ret;
    __asm__ volatile("syscall"
                     : "=a"(ret)
                     : "a"(nr), "D"(a0), "S"(a1)
                     : "rcx", "r11", "memory");
    return ret;
}
#elif defined(__aarch64__)
static long sys2(long nr, long a0, long a1) {
    register long x8 __asm__("x8") = nr;
    register long x0 __asm__("x0") = a0;
    register long x1 __asm__("x1") = a1;
    __asm__ volatile("svc 0" : "+r"(x0) : "r"(x8), "r"(x1) : "memory");
    return x0;
}
#else
#error "unsupported architecture"
#endif

static unsigned long append_str(char *out, unsigned long at, const char *text) {
    while (*text != '\0') {
        out[at++] = *text++;
    }
    return at;
}

static unsigned long append_int(char *out, unsigned long at, int value) {
    char digits[12];
    int count = 0;
    if (value == 0) {
        digits[count++] = '0';
    }
    while (value > 0) {
        digits[count++] = (char)('0' + value % 10);
        value /= 10;
    }
    while (count > 0) {
        out[at++] = digits[--count];
    }
    return at;
}

static void emit(const char *line) {
    unsigned long length = 0;
    while (line[length] != '\0') {
        length++;
    }
    (void)sys2(3, (long)line, (long)length);
}

static void emit_value(const char *label, int value) {
    char line[64];
    unsigned long at = append_str(line, 0, label);
    at = append_int(line, at, value);
    line[at++] = '\n';
    (void)sys2(3, (long)line, (long)at);
}

static int fill_file(void) {
    int fd = open(PATH, O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        return -1;
    }
    unsigned char page[PAGE];
    for (unsigned long index = 0; index < PAGE; index++) {
        page[index] = 0x5a;
    }
    for (unsigned long index = 0; index < PAGES; index++) {
        if (write(fd, page, PAGE) != (long)PAGE) {
            (void)close(fd);
            return -1;
        }
    }
    return close(fd);
}

static int write_page(unsigned long page, unsigned char value) {
    int fd = open(PATH, O_WRONLY);
    if (fd < 0) {
        return -1;
    }
    unsigned char byte = value;
    long written = pwrite(fd, &byte, 1, (off_t)(page * PAGE));
    (void)close(fd);
    return written == 1 ? 0 : -1;
}

static int provider_byte(unsigned long page) {
    int fd = open(PATH, O_RDONLY);
    if (fd < 0) {
        return -1;
    }
    unsigned char byte = 0;
    long read_count = pread(fd, &byte, 1, (off_t)(page * PAGE));
    (void)close(fd);
    return read_count == 1 ? (int)byte : -1;
}

int main(void) {
    emit("reuse: start\n");
    if (fill_file() != 0) {
        emit("reuse: fail fill\n");
        return 1;
    }

    // The first mapping holds the file identity; its OFD is closed before the overlapping maps.
    int first_fd = open(PATH, O_RDONLY);
    if (first_fd < 0) {
        emit("reuse: fail first open\n");
        return 1;
    }
    void *first = mmap(0, PAGES * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE, first_fd, 0);
    if (first == MAP_FAILED) {
        emit("reuse: fail first map\n");
        return 1;
    }
    (void)close(first_fd);

    // Two new private mappings at different offsets overlap the first range. Their MAP calls must
    // not read the file.
    int map_fd = open(PATH, O_RDONLY);
    if (map_fd < 0) {
        emit("reuse: fail map open\n");
        return 1;
    }
    void *second = mmap(0, 4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE, map_fd, 2 * PAGE);
    void *third = mmap(0, 4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE, map_fd, 4 * PAGE);
    (void)close(map_fd);
    if (second == MAP_FAILED || third == MAP_FAILED) {
        emit("reuse: fail overlap map\n");
        return 1;
    }

    // Change the provider bytes after MAP and before the first touch.
    if (write_page(2, 0x22) != 0 || write_page(5, 0x33) != 0) {
        emit("reuse: fail pwrite\n");
        return 1;
    }
    int page2 = ((volatile unsigned char *)second)[0];
    int page5 = ((volatile unsigned char *)third)[PAGE];
    emit_value("reuse: page2=", page2);
    emit_value("reuse: page5=", page5);

    // A private write stays private: the provider keeps the file byte.
    ((volatile unsigned char *)second)[0] = 0x44;
    int provider = provider_byte(2);
    emit_value("reuse: provider=", provider);

    int child_ok = 0;
    pid_t child = fork();
    if (child == 0) {
        int ok = ((volatile unsigned char *)second)[0] == 0x44 &&
                 ((volatile unsigned char *)third)[PAGE] == 0x33;
        _exit(ok ? 0 : 1);
    }
    if (child > 0) {
        int status = 0;
        if (waitpid(child, &status, 0) == child) {
            child_ok = WIFEXITED(status) && WEXITSTATUS(status) == 0;
        }
    }
    emit_value("reuse: child=", child_ok);

    (void)munmap(first, PAGES * PAGE);
    (void)munmap(second, 4 * PAGE);
    (void)munmap(third, 4 * PAGE);

    if (page2 != 0x22 || page5 != 0x33 || provider != 0x22 || child_ok != 1) {
        emit("reuse: fail checks\n");
        return 1;
    }
    emit("reuse: ok\n");
    return 0;
}

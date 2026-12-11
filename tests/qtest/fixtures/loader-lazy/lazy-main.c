// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// VF01 loader-lazy target. It runs after the loader has mapped the DSO, changes the first page of
// the DSO's file-backed data and then reads the mapping. A demand-paged mapping sees the new
// byte; a prefaulted mapping still sees the old file byte. It also checks the exact p_filesz tail,
// the anonymous BSS, the relocated RELRO pointer and that the executable text stays read-only.

#include <fcntl.h>
#include <signal.h>
#include <stddef.h>
#include <sys/wait.h>
#include <unistd.h>

#define VF01_DATA_BYTES (4 * 4096 - 0x100)
#define VF01_BSS_BYTES 8192
#define VF01_PATH "/tmp/vf01/libvf01lazy.so"

extern unsigned char vf01_file_data[];
extern unsigned char vf01_bss[];
extern int vf01_value;
extern const char *const vf01_relro_pointer;
extern int vf01_value_fn(void);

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

static int file_byte(unsigned char value) {
    int fd = open(VF01_PATH, O_WRONLY);
    if (fd < 0) {
        return -1;
    }
    long written = pwrite(fd, &value, 1, VF01_DATA_FILE_OFF);
    (void)close(fd);
    return written == 1 ? 0 : -1;
}

static int bss_is_zero(void) {
    for (unsigned long index = 0; index < VF01_BSS_BYTES; index++) {
        if (vf01_bss[index] != 0) {
            return 0;
        }
    }
    return 1;
}

static int text_is_read_only(void) {
    pid_t child = fork();
    if (child == 0) {
        *(volatile unsigned char *)(void *)&vf01_value_fn = 0x90;
        _exit(0);
    }
    if (child < 0) {
        return -1;
    }
    int status = 0;
    if (waitpid(child, &status, 0) != child) {
        return -1;
    }
    return WIFSIGNALED(status) && WTERMSIG(status) == SIGSEGV;
}

int main(void) {
    emit("vf01: start\n");
    volatile unsigned char *page = (volatile unsigned char *)vf01_file_data;

    // The first access to the page happens after the provider bytes changed. A prefault in the
    // loader would have installed the old page and this read would return 0x5a.
    if (file_byte(0x22) != 0) {
        emit("vf01: fail pwrite\n");
        return 1;
    }
    int lazy = page[0];
    emit_value("vf01: lazy byte=", lazy);
    if (lazy != 0x22) {
        emit("vf01: fail prefault\n");
        return 1;
    }

    int last = page[VF01_DATA_BYTES - 1];
    emit_value("vf01: file tail=", last);
    int value = vf01_value;
    emit_value("vf01: value=", value);
    int bss = bss_is_zero();
    emit_value("vf01: bss zero=", bss);
    int relro = vf01_relro_pointer != 0 &&
                vf01_relro_pointer[0] == 'v' && vf01_relro_pointer[1] == 'f' &&
                vf01_relro_pointer[2] == '0' && vf01_relro_pointer[3] == '1';
    emit_value("vf01: relro=", relro);
    int text = text_is_read_only();
    emit_value("vf01: rx fault=", text);

    if (last != 0x5a || value != 45 || bss != 1 || relro != 1 || text != 1) {
        emit("vf01: fail checks\n");
        return 1;
    }
    emit("vf01: ok\n");
    return 0;
}

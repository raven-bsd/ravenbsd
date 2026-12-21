// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Check writer exclusion while a DSO is live, the exact file tail, anonymous
// BSS, the relocated RELRO pointer and non-writable executable text.

#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <sys/wait.h>
#include <unistd.h>

#define VF01_DATA_BYTES (4 * 4096 - 0x100)
#define VF01_BSS_BYTES 8192
#define VF01_PATH VF01_DIR "/libvf01lazy.so"

extern unsigned char vf01_file_data[];
extern unsigned char vf01_bss[];
extern int vf01_value;
extern const char *const vf01_relro_pointer;
extern int vf01_value_fn(void);
#ifdef VF01_UFS
extern int *vf01_tls_slot(void);
extern unsigned char *vf01_cow_page(void);
#endif
#ifdef VF01_CRYPTO
extern unsigned long OpenSSL_version_num(void);
#endif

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

static int excludes_writers(void) {
    int fd = open(VF01_PATH, O_WRONLY);
    if (fd < 0) {
        return errno == ETXTBSY;
    }
    (void)close(fd);
    return 0;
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

#ifdef VF01_UFS
static int verify_overlap(char tag) {
    int *tls = vf01_tls_slot();
    unsigned char *data = vf01_cow_page();
    if (*tls != 17 || *data != 0x5a) {
        return 0;
    }
    *tls = tag;
    *data = tag;
    const uintptr_t text[] = {
        (uintptr_t)vf01_value_fn,
#ifdef VF01_CRYPTO
        (uintptr_t)OpenSSL_version_num,
#endif
    };
#ifdef VF01_CRYPTO
    if (OpenSSL_version_num() == 0) {
        return 0;
    }
#endif
    char release;
    if (write(STDOUT_FILENO, &text, sizeof(text)) != sizeof(text) ||
        read(STDIN_FILENO, &release, 1) != 1 || release != 'y') {
        return 0;
    }
    return *tls == tag && *data == tag && vf01_value_fn() == 45;
}

int main(int argc, char **argv) {
    if (argc != 2 || !verify_overlap(argv[1][0])) {
        emit("vf01: fail COW or TLS\n");
        return 1;
    }
    emit("vf01: COW and TLS isolated\n");
#else
int main(void) {
#endif
    emit("vf01: start\n");
    volatile unsigned char *page = (volatile unsigned char *)vf01_file_data;

    // The loader has closed the original descriptor. Only the live text
    // mappings own the file's writer exclusion now.
    if (!excludes_writers()) {
        emit("vf01: fail writer exclusion\n");
        return 1;
    }
    emit("vf01: writer excluded\n");
    int first = page[0];
    emit_value("vf01: file byte=", first);
    if (first != 0x5a) {
        emit("vf01: fail file byte\n");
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

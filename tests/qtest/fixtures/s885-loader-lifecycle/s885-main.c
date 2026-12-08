// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S885 loader lifecycle: a constructor calls dlopen and dl_iterate_phdr, a dependency chain
// records constructor order, a broken DSO fails and is retried, and a lower-index object is
// closed before dladdr/dl_iterate_phdr on a higher one. Output uses DEBUG_WRITE directly so
// the serial transcript does not depend on stdio.

#include <dlfcn.h>
#include <link.h>
#include <stddef.h>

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

static void emit2(const char *prefix, int first) {
    char line[96];
    unsigned long at = append_str(line, 0, prefix);
    at = append_str(line, at, " ");
    at = append_int(line, at, first);
    line[at++] = '\n';
    (void)sys2(3, (long)line, (long)at);
}

static void emit4(const char *prefix, int a, int b, int c) {
    char line[128];
    unsigned long at = append_str(line, 0, prefix);
    at = append_str(line, at, " ");
    at = append_int(line, at, a);
    at = append_str(line, at, " ");
    at = append_int(line, at, b);
    at = append_str(line, at, " ");
    at = append_int(line, at, c);
    line[at++] = '\n';
    (void)sys2(3, (long)line, (long)at);
}

static int contains(const char *text, const char *needle) {
    if (text == NULL || needle == NULL) {
        return 0;
    }
    for (; *text != '\0'; text++) {
        const char *left = text;
        const char *right = needle;
        while (*left != '\0' && *right != '\0' && *left == *right) {
            left++;
            right++;
        }
        if (*right == '\0') {
            return 1;
        }
    }
    return 0;
}

static int seen_dep;
static int seen_root;
static int order_first;
static int ctor_open;
static int ctor_iter;

void s885_record(int stage) {
    if (stage == 1) {
        seen_dep = 1;
    } else if (stage == 2) {
        seen_root = 1;
        order_first = seen_dep;
    } else if (stage == 3) {
        ctor_open = 1;
    } else if (stage == 4) {
        ctor_iter = 1;
    }
}

static int iterate_b(struct dl_phdr_info *info, size_t size, void *data) {
    (void)size;
    if (info != NULL && contains(info->dlpi_name, "libs885b.so")) {
        *(int *)data = 1;
    }
    return 0;
}

int main(void) {
    emit("s885: start\n");
    /* The constructor of libs885ctor.so calls dlopen and dl_iterate_phdr on this thread. */
    void *ctor = dlopen("libs885ctor.so", RTLD_NOW | RTLD_GLOBAL);
    emit4("s885: ctor", ctor != NULL, ctor_open, ctor_iter);
    emit4("s885: order", seen_dep, seen_root, order_first);

    void *broken = dlopen("libs885broken.so", RTLD_NOW);
    emit2("s885: broken", broken == NULL);
    void *retry = dlopen("libs885retry.so", RTLD_NOW);
    emit2("s885: retry", retry != NULL);

    void *low = dlopen("libs885a.so", RTLD_NOW);
    void *high = dlopen("libs885b.so", RTLD_NOW);
    int sparse_ok = 0;
    if (low != NULL && high != NULL) {
        int (*b_fn)(void) = (int (*)(void))dlsym(high, "b_fn");
        Dl_info info;
        int located = 0;
        int iterated = 0;
        if (b_fn != NULL && dladdr((void *)b_fn, &info) != 0) {
            located = contains(info.dli_fname, "libs885b.so");
        }
        /* Closing the lower-index object must not hide the higher live object. */
        (void)dlclose(low);
        if (b_fn != NULL && dladdr((void *)b_fn, &info) != 0) {
            located = located && contains(info.dli_fname, "libs885b.so");
        }
        (void)dl_iterate_phdr(iterate_b, &iterated);
        sparse_ok = located && iterated && b_fn() == 9;
        (void)dlclose(high);
    }
    emit2("s885: sparse", sparse_ok);
    emit("s885: ok\n");
    return 0;
}

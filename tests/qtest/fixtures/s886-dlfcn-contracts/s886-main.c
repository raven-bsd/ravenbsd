/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/*
 * S886 public dlfcn contracts.
 *
 * The dynamic main and its two DSOs prove, through the exported C ABI:
 *   R01  dlopen(NULL) returns the main object and dlsym finds a main symbol.
 *   R02  dlsym(RTLD_NEXT, ...) called from a DSO starts after the calling DSO.
 *   R03  dlinfo(RTLD_DI_LINKMAP) returns a live link_map with the object fields and links.
 *   R04  two threads keep independent dlerror messages and the pointer stays valid.
 *
 * Output uses DEBUG_WRITE directly so the serial transcript does not depend on stdio.
 */

#include <dlfcn.h>
#include <link.h>
#include <pthread.h>
#include <sched.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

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

static void emit(const char *line) {
    unsigned long length = 0;
    while (line[length] != '\0') {
        length++;
    }
    (void)sys2(3, (long)line, (long)length);
}

static unsigned long append_int(char *out, unsigned long at, int value) {
    char digits[12];
    int count = 0;
    if (value < 0) {
        out[at++] = '-';
        value = -value;
    }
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

static void emit_result(const char *name, int ok) {
    char line[96];
    unsigned long at = append_str(line, 0, "s886: ");
    at = append_str(line, at, name);
    at = append_str(line, at, ok ? " 1\n" : " 0\n");
    (void)sys2(3, (long)line, (long)at);
}

static void emit_text(const char *name, const char *text) {
    char line[256];
    unsigned long at = append_str(line, 0, "s886: ");
    at = append_str(line, at, name);
    at = append_str(line, at, " ");
    at = append_str(line, at, text == NULL ? "(null)" : text);
    line[at++] = '\n';
    (void)sys2(3, (long)line, (long)at);
}

static void emit_value(const char *name, int value) {
    char line[96];
    unsigned long at = append_str(line, 0, "s886: ");
    at = append_str(line, at, name);
    at = append_str(line, at, " ");
    at = append_int(line, at, value);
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

static volatile int ready[2];
static volatile int read_done[2];
static volatile int finished[2];
static volatile int thread_result[2];
static char *thread_message[2];
static const char *thread_path[2] = {
    "/tmp/s886/missing-a.so",
    "/tmp/s886/missing-b.so",
};
static const char *thread_name[2] = {"missing-a.so", "missing-b.so"};

static void wait_flag(volatile int *flag) {
    while (__atomic_load_n(flag, __ATOMIC_ACQUIRE) == 0) {
        sched_yield();
    }
}

static void wait_array(volatile int *flags, int count) {
    for (;;) {
        int seen = 0;
        for (int index = 0; index < count; index++) {
            if (__atomic_load_n(&flags[index], __ATOMIC_ACQUIRE) != 0) {
                seen++;
            }
        }
        if (seen == count) {
            return;
        }
        sched_yield();
    }
}

static void *thread_main(void *argument) {
    int index = (int)(intptr_t)argument;
    (void)dlopen(thread_path[index], RTLD_NOW);
    emit_value(index == 0 ? "worker-a-open" : "worker-b-open", 1);
    __atomic_store_n(&ready[index], 1, __ATOMIC_RELEASE);
    wait_array(ready, 2);
    char *first = dlerror();
    emit_text(index == 0 ? "worker-a-msg" : "worker-b-msg", first);
    emit_value(index == 0 ? "worker-a-first" : "worker-b-first",
               contains(first, thread_name[index]) ? 1 : 0);
    if (!contains(first, thread_name[index])) {
        thread_result[index] = 1;
        __atomic_store_n(&finished[index], 1, __ATOMIC_RELEASE);
        return (void *)1;
    }
    thread_message[index] = first;
    __atomic_store_n(&read_done[index], 1, __ATOMIC_RELEASE);
    /* The loader error set by the main thread after this point must not overwrite this
     * thread's message. The pointer stays valid until this thread sets a new error. */
    wait_array(read_done, 2);
    int kept = contains(thread_message[index], thread_name[index]);
    emit_value(index == 0 ? "worker-a-kept" : "worker-b-kept", kept ? 1 : 0);
    if (!kept) {
        thread_result[index] = 2;
        __atomic_store_n(&finished[index], 1, __ATOMIC_RELEASE);
        return (void *)2;
    }
    char *second = dlerror();
    emit_value(index == 0 ? "worker-a-second" : "worker-b-second",
               second == NULL ? 1 : 0);
    thread_result[index] = second == NULL ? 0 : 3;
    __atomic_store_n(&finished[index], 1, __ATOMIC_RELEASE);
    return NULL;
}

__attribute__((visibility("default"))) int main_probe(void) { return 7; }

int main(void) {
    emit("s886: start\n");

    void *main_handle = dlopen(NULL, RTLD_NOW);
    int main_sym_ok = 0;
    if (main_handle != NULL) {
        int (*probe)(void) = (int (*)(void))dlsym(main_handle, "main_probe");
        if (probe != NULL && probe() == 7) {
            main_sym_ok = 1;
        }
    }
    emit_result("null-open", main_handle != NULL);
    emit_result("null-sym", main_sym_ok);
    emit_result("noload", dlopen(NULL, RTLD_NOLOAD) != NULL);

    void *next = dlopen("libs886next.so", RTLD_NOW | RTLD_GLOBAL);
    void *later = dlopen("libs886b.so", RTLD_NOW | RTLD_GLOBAL);
    int next_ok = 0;
    if (next != NULL && later != NULL) {
        int (*next_probe)(void) = (int (*)(void))dlsym(next, "next_probe");
        if (next_probe != NULL && next_probe() == 22) {
            next_ok = 1;
        }
    }
    emit_result("next", next_ok);

    int linkmap_ok = 0;
    int invalid_ok = 0;
    if (later != NULL) {
        struct link_map *map = NULL;
        if (dlinfo(later, RTLD_DI_LINKMAP, &map) == 0 && map != NULL) {
            int fields = map->l_addr != 0 && map->l_ld != NULL &&
                         contains(map->l_name, "libs886b.so");
            int links = map->l_prev != NULL && map->l_prev->l_next == map &&
                        (map->l_next == NULL || map->l_next->l_prev == map) &&
                        map->l_prev->l_addr != map->l_addr;
            linkmap_ok = fields && links;
        }
        struct link_map *main_map = NULL;
        if (main_handle != NULL && dlinfo(main_handle, RTLD_DI_LINKMAP, &main_map) == 0 &&
            main_map != NULL) {
            linkmap_ok = linkmap_ok && contains(main_map->l_name, "s886-main");
        } else {
            linkmap_ok = 0;
        }
        struct link_map *bad = NULL;
        if (dlinfo((void *)(uintptr_t)0xdeadbeef, RTLD_DI_LINKMAP, &bad) == -1 &&
            bad == NULL) {
            char *error = dlerror();
            if (error != NULL) {
                invalid_ok = 1;
            }
        }
        if (dlinfo(later, 99, &bad) == -1) {
            char *error = dlerror();
            invalid_ok = invalid_ok && error != NULL;
        }
    }
    emit_result("linkmap", linkmap_ok);
    emit_result("linkmap-invalid", invalid_ok);

    int thread_ok = 0;
    pthread_t threads[2];
    int created = 1;
    emit("s886: threads\n");
    for (int index = 0; index < 2; index++) {
        if (pthread_create(&threads[index], NULL, thread_main,
                           (void *)(intptr_t)index) != 0) {
            created = 0;
        }
    }
    emit_result("threads-created", created);
    if (created) {
        for (int index = 0; index < 2; index++) {
            (void)pthread_detach(threads[index]);
        }
        wait_array(ready, 2);
        emit("s886: threads-ready\n");
        /* A loader error on the main thread after both workers published their errors
         * must not consume or overwrite either worker message. */
        (void)dlopen("/tmp/s886/missing-main.so", RTLD_NOW);
        char *own = dlerror();
        int own_ok = contains(own, "missing-main.so") && dlerror() == NULL;
        emit_result("threads-main-error", own_ok);
        for (int index = 0; index < 2; index++) {
            __atomic_store_n(&read_done[index], 1, __ATOMIC_RELEASE);
        }
        wait_array(finished, 2);
        int workers_ok = thread_result[0] == 0 && thread_result[1] == 0;
        emit_result("threads-worker-a", thread_result[0] == 0);
        emit_result("threads-worker-b", thread_result[1] == 0);
        thread_ok = own_ok && workers_ok;
    }
    emit_result("thread-local", thread_ok);

    int all = main_handle != NULL && main_sym_ok && next_ok && linkmap_ok && invalid_ok &&
              thread_ok;
    emit(all ? "s886: ok\n" : "s886: fail\n");
    return all ? 0 : 1;
}

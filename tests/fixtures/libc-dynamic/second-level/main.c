/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K600-139 second-level DT_NEEDED case. The program needs `libplug.so`, and `libplug.so`
 * needs `libc-child`; the loader must load, map, relocate and initialise the second-level
 * object before the middle object's constructor and before main runs.
 */

#define RL_CASE "libc-dynamic-second-level"
#include "rl_test.h"

#include <link.h>
#include <stdint.h>
#include <string.h>

extern int mid_add(int left, int right);
extern int mid_chain(void);
extern int mid_inited;
extern int mid_order;

struct visit {
    int count;
    int mid_seen;
    int chain_seen;
};

static int visit_callback(struct dl_phdr_info *info, size_t size, void *data)
{
    struct visit *visit = data;

    (void)size;
    visit->count++;
    if (info->dlpi_name != NULL) {
        if (strstr(info->dlpi_name, "libplug.so") != NULL) {
            visit->mid_seen = 1;
        }
        if (strstr(info->dlpi_name, "libc-child") != NULL) {
            visit->chain_seen = 1;
        }
    }
    return 0;
}

int main(void)
{
    struct visit visit = { 0, 0, 0 };

    rl_out("libc-dynamic-second-level: start");
    dl_iterate_phdr(visit_callback, &visit);
    RL_CHECK("objects", visit.count >= 4 && visit.mid_seen && visit.chain_seen);
    RL_CHECK("add", mid_add(2, 3) == 5);
    RL_CHECK("chain", mid_chain() == 42);
    RL_CHECK("init", mid_inited == 1 && mid_order == 1);
    rl_out("libc-dynamic-second-level: done");
    return rl_finish();
}

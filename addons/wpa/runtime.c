/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/* Use hostap's own ordered timeout queue without blocking the WLAN event loop. */
#include "utils/eloop.c"

int raven_wpa_timers(void)
{
    for (unsigned i = 0; i < 32; ++i) {
        struct eloop_timeout *t = dl_list_first(&eloop.timeout, struct eloop_timeout, list);
        struct os_reltime now;
        if (!t) return 0;
        if (os_get_reltime(&now)) return -1;
        if (os_reltime_before(&now, &t->time)) return 0;
        eloop_timeout_handler handler = t->handler;
        void *ctx = t->eloop_data, *user = t->user_data;
        eloop_remove_timeout(t);
        handler(ctx, user);
    }
    return -1;
}

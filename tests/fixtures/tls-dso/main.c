/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K600-TLS-DSO main program: the dynamically linked executable calls the shared object's
 * general-dynamic TLS accessors. The DSO's first access is the ruby Init_native_thread
 * shape: with libc's executable-only DTV the resolver returns NULL and the DSO would
 * fault; with the loader's lazy resolver it returns the module block and the initial
 * image. The executable deliberately does not reference the TLS symbol directly (that
 * would be an initial-exec copy relocation, a different path).
 */

#define RL_CASE "tls-dso"
#include "rl_test.h"

#define DSO_TLS_INITIAL 0x1122334455667788L
#define DSO_TLS_WRITTEN 0x0f0e0d0c0b0a0908L

extern long *dso_tls_address(void);
extern long dso_tls_get(void);
extern void dso_tls_set(long value);

int main(void)
{
    long *address;

    rl_out("tls-dso: start");
    address = dso_tls_address();
    RL_CHECK("address", address != NULL);
    if (address != NULL) {
        RL_CHECK("initial", *address == DSO_TLS_INITIAL);
        RL_CHECK("getter", dso_tls_get() == DSO_TLS_INITIAL);
        dso_tls_set(DSO_TLS_WRITTEN);
        RL_CHECK("direct write", *address == DSO_TLS_WRITTEN);
        dso_tls_set(DSO_TLS_INITIAL);
        RL_CHECK("setter", *address == DSO_TLS_INITIAL);
    }
    return rl_finish();
}

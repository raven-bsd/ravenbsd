/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K600-139: LD_LIBRARY_PATH must reach the loader. The first run re-executes itself with
 * LD_LIBRARY_PATH=/bin; the second run dlopens /usr/lib/libplug.so, whose own DT_NEEDED
 * `libc-child` lives in /bin and has no RPATH, so only the environment path can find it.
 */

#define RL_CASE "libc-env-library-path"
#include "rl_test.h"

#include <dlfcn.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv)
{
    void *handle;
    int (*mid_chain)(void);

    rl_out("libc-env-library-path: start");
    if (argc < 2 || strcmp(argv[1], "second") != 0) {
        char *second[3];

        second[0] = argv[0];
        second[1] = "second";
        second[2] = NULL;
        RL_CHECK("setenv", setenv("LD_LIBRARY_PATH", "/usr/bin", 1) == 0);
        rl_out("libc-env-library-path: reexec");
        execv("/usr/libexec/libc-test", second);
        RL_CHECK("exec", 0);
        return rl_finish();
    }

    rl_out("libc-env-library-path: second");
    rl_out(getenv("LD_LIBRARY_PATH") != NULL ? "libc-env-library-path: env set"
                                             : "libc-env-library-path: env missing");
    handle = dlopen("/usr/lib/libplug.so", RTLD_NOW);
    RL_CHECK("dlopen", handle != NULL);
    if (handle == NULL) {
        const char *error = dlerror();

        rl_out(error != NULL ? error : "libc-env-library-path: no dlerror");
    }
    if (handle != NULL) {
        mid_chain = (int (*)(void))dlsym(handle, "mid_chain");
        RL_CHECK("dlsym", mid_chain != NULL);
        if (mid_chain != NULL) {
            RL_CHECK("chain", mid_chain() == 42);
        }
    }
    rl_out("libc-env-library-path: done");
    return rl_finish();
}

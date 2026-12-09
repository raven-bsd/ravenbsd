/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * S940 child: observes the descriptor map and the initial signal-state page the parent's
 * posix_spawn request produced. The auxiliary-vector keys are the ones the native launch
 * boundary writes (AT_RAVEN_SIGMASK/SIGDEFAULT/SIGIGNORE).
 */

#define RL_CASE "spawn-actions-child"
#include "rl_test.h"

#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define AT_RAVEN_SIGMASK 0x7008UL
#define AT_RAVEN_SIGIGNORE 0x700AUL

/* `getauxval` answers the retained standard keys only. Read the custom Raven keys straight from
 * the initial stack: the auxiliary vector follows the NULL-terminated environment array. */
static unsigned long auxv_value(unsigned long key)
{
    extern char **environ;
    char **env = environ;
    unsigned long *auxv;
    int index;

    if (env == NULL) {
        return 0;
    }
    while (*env != NULL) {
        env++;
    }
    auxv = (unsigned long *)(env + 1);
    for (index = 0; index < 64; index++) {
        unsigned long candidate = auxv[index * 2];

        if (candidate == 0) {
            break;
        }
        if (candidate == key) {
            return auxv[index * 2 + 1];
        }
    }
    return 0;
}

static int line_one(int fd)
{
    char buffer[32];
    ssize_t count = read(fd, buffer, sizeof(buffer) - 1);

    if (count <= 0) {
        return 0;
    }
    buffer[count] = '\0';
    return strncmp(buffer, "line one", 8) == 0;
}

static int has_signal(unsigned long key, int signo)
{
    unsigned long address = auxv_value(key);
    const unsigned char *set;
    int index;

    if (address == 0 || signo < 1 || signo > 64) {
        return 0;
    }
    set = (const unsigned char *)(uintptr_t)address;
    index = signo - 1;
    return (set[index / 8] >> (index % 8)) & 1;
}

static int signal_env(const char *name)
{
    const char *value = getenv(name);

    return value == NULL ? 0 : atoi(value);
}

int main(void)
{
    const char *name = getenv("SA_CASE");
    int ok = 0;

    if (name == NULL) {
        name = "missing";
    }
    if (strcmp(name, "baseline") == 0) {
        ok = 1;
    } else if (strcmp(name, "addopen") == 0) {
        ok = line_one(5);
    } else if (strcmp(name, "ordered") == 0) {
        errno = 0;
        ok = line_one(7) && fcntl(6, F_GETFD) == -1 && errno == EBADF;
    } else if (strcmp(name, "attrs") == 0 || strcmp(name, "inherit") == 0) {
        int mask_signal = signal_env("SA_MASK_SIG");
        int ignore_signal = signal_env("SA_IGNORE_SIG");

        ok = has_signal(AT_RAVEN_SIGMASK, mask_signal)
             && has_signal(AT_RAVEN_SIGIGNORE, ignore_signal);
        if (strcmp(name, "attrs") == 0) {
            ok = ok && !has_signal(AT_RAVEN_SIGMASK, 30);
        }
    } else if (strcmp(name, "many") == 0) {
        errno = 0;
        ok = fcntl(1500, F_GETFD) != -1 && line_one(1500);
    }

    if (ok) {
        rl_pass(name);
        return 0;
    }
    rl_fail(name, __FILE__, __LINE__);
    return 1;
}

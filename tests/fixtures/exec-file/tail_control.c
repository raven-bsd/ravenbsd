/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * This library is a separate file from the test PIE. The process can keep
 * running here after unmapping the PIE's only executable page.
 */

#include <errno.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 4096

static void report(int control, char reply)
{
    if (write(control, &reply, 1) != 1) {
        _exit(1);
    }
}

_Noreturn void tail_control(void *page, int control, int inherited, char *image)
{
    if (mprotect(page, PAGE, PROT_READ | PROT_WRITE | PROT_EXEC) != -1 || errno != EACCES) {
        _exit(2);
    }
    report(control, 'r');

    pid_t child = 0;
    char command;
    while (read(control, &command, 1) == 1) {
        switch (command) {
        case 'f':
            if (inherited < 0 || (child = fork()) < 0) {
                _exit(3);
            }
            if (child == 0) {
                close(control);
                control = inherited;
                report(control, 'f');
            } else {
                close(inherited);
            }
            inherited = -1;
            break;
        case 'b': {
            char *argv[] = {(char *)"e06-fail:M", (char *)"e06-tail-split", NULL};
            char *envp[] = {NULL};
            if (execve(image, argv, envp) != -1 || errno != ENOMEM) {
                _exit(4);
            }
            report(control, 'b');
            break;
        }
        case 'u':
            if (munmap(page, PAGE) != 0) {
                _exit(5);
            }
            report(control, 'u');
            break;
        case 'e':
            if (child > 0) {
                int status;
                if (waitpid(child, &status, 0) != child ||
                    !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
                    _exit(6);
                }
            }
            _exit(0);
        default:
            _exit(7);
        }
    }
    _exit(1);
}

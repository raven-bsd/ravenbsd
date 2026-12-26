// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// K570 test-only exec helper. The release SSH account uses /usr/bin/rsh, whose builtins do not
// include the POSIX `exec` special builtin, while `pty-path-gate.py` runs `exec /usr/libexec/pty-path`
// so the probe stays in the SSH session that owns the controlling terminal. This helper is the
// same operation as the builtin for that one command: replace the process image and inherit the
// session, process group and descriptors. It is test tooling, not product code.

#include <errno.h>
#include <stdio.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc < 2) {
        errno = EINVAL;
        perror("exec");
        return 127;
    }
    execv(argv[1], &argv[1]);
    perror("exec");
    return 127;
}

/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * S952: the spawned child asserts that the three descriptors it inherited are ttys and
 * reports one marker before exiting. A failure here is a real inheritance defect, not a
 * harness failure.
 */

#define RL_CASE "spawn-tty-inherit-child"
#include "rl_test.h"

#include <unistd.h>

int main(void)
{
    rl_out("spawn-tty-inherit-child: start");
    RL_CHECK("inherited tty", isatty(0) == 1 && isatty(1) == 1 && isatty(2) == 1);
    return rl_finish();
}

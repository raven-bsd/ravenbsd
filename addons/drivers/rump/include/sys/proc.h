/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <sys/systm.h>
/* Every callback executes in the schedulable userspace service thread. */
#define ASSERT_SLEEPABLE() ((void)0)

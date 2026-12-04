/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K631 regression probe: the libev port backend needs the Solaris names
 * ETIME and EBADFD from <errno.h> and uint_t from <sys/types.h>.
 */
#include <errno.h>
#include <sys/types.h>

static int k631_errno = ETIME + EBADFD;
static uint_t k631_value;

int main(void)
{
	k631_value = (uint_t)k631_errno;
	return k631_value == 0;
}

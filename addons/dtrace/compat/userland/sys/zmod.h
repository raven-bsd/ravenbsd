/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_ZMOD_H
#define RAVEN_DTRACE_SYS_ZMOD_H

#include <stddef.h>

/* The libctf zlib adapter returns zlib's status code directly. */
#ifndef Z_OK
#define Z_OK 0
#endif

int z_uncompress(void *dst, size_t *dstlen, const void *src, size_t srclen);
const char *z_strerror(int error);

#endif

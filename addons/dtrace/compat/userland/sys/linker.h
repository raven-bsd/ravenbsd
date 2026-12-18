/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_LINKER_H
#define RAVEN_DTRACE_SYS_LINKER_H

#include_next <sys/linker.h>
#include <sys/elf.h>

/* The supported Raven targets both use LP64 kernel ELF images. */
typedef Elf64_Addr Elf_Addr;

#endif

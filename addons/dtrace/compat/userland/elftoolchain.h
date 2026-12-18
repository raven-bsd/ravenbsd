/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_ELFTOOLCHAIN_H
#define RAVEN_DTRACE_ELFTOOLCHAIN_H

#define LIBELF_CLASS ELFCLASS64
#define LIBELF_BYTEORDER ELFDATA2LSB
#if defined(__aarch64__)
#define LIBELF_ARCH EM_AARCH64
#elif defined(__x86_64__)
#define LIBELF_ARCH EM_X86_64
#else
#error Unsupported Raven architecture
#endif

#define ELFTC_VCSID(id) __asm__(".ident\t\"" id "\"")

#endif

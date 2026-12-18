/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_UNR_H
#define RAVEN_DTRACE_SYS_UNR_H

struct mtx;
struct unrhdr;

/* DTrace always supplies a shared mutex, and uses inclusive integer bounds. */
struct unrhdr *new_unrhdr(int, int, struct mtx *);
void delete_unrhdr(struct unrhdr *);
int alloc_unr(struct unrhdr *);
void free_unr(struct unrhdr *, unsigned int);

#endif

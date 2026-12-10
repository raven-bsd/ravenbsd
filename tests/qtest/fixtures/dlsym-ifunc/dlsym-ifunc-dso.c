/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/*
 * S1009 dlsym IFUNC/TLS fixture DSO.
 *
 * `ifunc_sym` is an STT_GNU_IFUNC: its symbol value is the resolver, not the implementation.
 * `tls_sym` is an STT_TLS definition with an initial-exec address calculation, so the dlsym
 * address and `&tls_sym` are the same TP-relative address in the calling thread.
 */

static int impl_one(void) { return 0x5a; }

static void *resolve_ifunc(void) { return (void *)impl_one; }

int ifunc_sym(void) __attribute__((ifunc("resolve_ifunc")));

__thread int tls_sym __attribute__((tls_model("initial-exec"))) = 0x1234;

int *tls_sym_address(void) { return &tls_sym; }

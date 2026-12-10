// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S882 dependency probe. Two builds share the soname `libs882probe.so`: the trusted copy in
// /tmp/s882-trusted reports ID 1 and the attacker copy in /tmp/s882-env reports ID 2. The
// constructor records which copy the loader mapped in `s882_lib_id`, so the program's own
// output proves a constructor ran and which object it came from.

#ifndef PROBE_ID
#error "PROBE_ID must be defined"
#endif

int s882_lib_id;

__attribute__((constructor)) static void s882_announce(void) { s882_lib_id = PROBE_ID; }

int s882_probe(void) { return PROBE_ID; }

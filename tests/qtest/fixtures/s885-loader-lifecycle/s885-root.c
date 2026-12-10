// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S885 dependent object: its constructor records stage 2, after its dependency ran.

extern void s885_record(int stage);

__attribute__((constructor)) static void s885_root_init(void) { s885_record(2); }

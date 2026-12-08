// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S885 dependency: its constructor records stage 1 through the main program.

extern void s885_record(int stage);

__attribute__((constructor)) static void s885_dep_init(void) { s885_record(1); }

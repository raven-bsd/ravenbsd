// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S944 `$ORIGIN` library. The image's DT_RUNPATH names `$ORIGIN/lib`; the loader must expand
// the executable's directory before opening the candidate.

int s944_origin_value(void) { return 2; }

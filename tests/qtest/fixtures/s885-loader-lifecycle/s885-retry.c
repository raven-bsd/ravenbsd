// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S885 retry object: a successful load after a failed one.

int retry_marker = 1;

int retry_fn(void) { return retry_marker; }

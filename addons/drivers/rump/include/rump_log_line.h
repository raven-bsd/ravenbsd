/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef RAVEN_RUMP_LOG_LINE_H
#define RAVEN_RUMP_LOG_LINE_H

#include <stddef.h>

/* A single-threaded rump host has one producer. The diagnostic syscall
 * accepts at most klog::MAX_BODY (1024) bytes, including the newline. */
struct rump_log_line {
	char data[1024];
	size_t used;
};

typedef void (*rump_log_sink)(const char *, size_t);

static inline void
rump_log_flush(struct rump_log_line *line, rump_log_sink emit)
{
	if (line->used != 0) {
		line->data[line->used++] = '\n';
		emit(line->data, line->used);
		line->used = 0;
	}
}

static inline void
rump_log_append(struct rump_log_line *line, rump_log_sink emit,
    const char *s, size_t n)
{
	for (size_t i = 0; i < n; ++i) {
		if (s[i] == '\n') {
			rump_log_flush(line, emit);
			continue;
		}
		line->data[line->used++] = s[i];
		if (line->used == sizeof(line->data) - 1)
			rump_log_flush(line, emit);
	}
}

#endif

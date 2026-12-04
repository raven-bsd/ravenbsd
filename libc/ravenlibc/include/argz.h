/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original declaration header for the NUL-separated argument-vector
 * API.  The function set and the error_t return convention are the published
 * interface; the behaviour was read from the GNU C library argz.h for
 * reference only.  No LGPL text is copied.
 */
#ifndef _ARGZ_H
#define _ARGZ_H

#include <sys/cdefs.h>
#include <stddef.h>

#ifndef __error_t_defined
#define __error_t_defined 1
typedef int error_t;
#endif

__BEGIN_DECLS

error_t argz_create(char *const argv[], char **argz, size_t *len);
error_t argz_create_sep(const char *string, int sep, char **argz, size_t *len);
size_t argz_count(const char *argz, size_t len);
void argz_extract(const char *argz, size_t len, char **argv);
void argz_stringify(char *argz, size_t len, int sep);
error_t argz_append(char **argz, size_t *argz_len, const char *buf, size_t buf_len);
error_t argz_add(char **argz, size_t *argz_len, const char *str);
error_t argz_add_sep(char **argz, size_t *argz_len, const char *string, int delim);
void argz_delete(char **argz, size_t *argz_len, char *entry);
error_t argz_insert(char **argz, size_t *argz_len, char *before, const char *entry);
error_t argz_replace(char **argz, size_t *argz_len, const char *str, const char *with,
    unsigned int *replace_count);
char *argz_next(const char *argz, size_t argz_len, const char *entry);

__END_DECLS

#endif /* _ARGZ_H */

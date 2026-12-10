/* SPDX-License-Identifier: MIT
 * Copyright (c) 2005-2020 Rich Felker, et al.
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: derived from musl:include/stdlib.h @ 7813e9119eb5fe681b6750b8a033a0490bca0941
 * (no per-file header upstream; covered by musl/COPYRIGHT; public header, notice kept under R-H6)
 * plus the OpenBSD/FreeBSD BSD extensions of doc 03 sections 3.1-3.4 and 3.8 and the C23 binary
 * prefix documentation. The musl register-alias block and `strtoi/strtou` are not provided
 * (RD-22); `MB_CUR_MAX` is `__ctype_get_mb_cur_max()` (H-3).
 *
 * Permission is hereby granted, free of charge, to any person obtaining
 * a copy of this software and associated documentation files (the
 * "Software"), to deal in the Software without restriction, including
 * without limitation the rights to use, copy, modify, merge, publish,
 * distribute, sublicense, and/or sell copies of the Software, and to
 * permit persons to whom the Software is furnished to do so, subject to
 * the following conditions:
 *
 * The above copyright notice and this permission notice shall be
 * included in all copies or substantial portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
 * EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
 * MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
 * IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
 * CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
 * TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
 * SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
 */
#ifndef _STDLIB_H
#define _STDLIB_H

#include <sys/cdefs.h>

__BEGIN_DECLS

#define __NEED_size_t
#define __NEED_wchar_t
#define __NEED_int32_t
#define __NEED_uint32_t
#define __NEED_dev_t
#define __NEED_mode_t
#if __POSIX_VISIBLE || __XSI_VISIBLE || __BSD_VISIBLE
#define __NEED_locale_t
#endif

#include <bits/alltypes.h>

#ifndef NULL
#if __cplusplus >= 201103L
#define NULL nullptr
#elif defined(__cplusplus)
#define NULL 0L
#else
#define NULL ((void*)0)
#endif
#endif

#define EXIT_FAILURE 1
#define EXIT_SUCCESS 0
#define RAND_MAX 0x7fffffff

typedef struct { int quot, rem; } div_t;
typedef struct { long quot, rem; } ldiv_t;
typedef struct { long long quot, rem; } lldiv_t;

/*
 * RavenBSD: bytes pass through in the C/POSIX locale and decode as UTF-8 otherwise; the current
 * thread's locale decides (H-3). The implementation lives in the locale crate.
 */
#define MB_CUR_MAX (__ctype_get_mb_cur_max())
size_t __ctype_get_mb_cur_max(void);

int atoi (const char *);
long atol (const char *);
long long atoll (const char *);
double atof (const char *);

float strtof (const char *__restrict, char **__restrict);
double strtod (const char *__restrict, char **__restrict);
long double strtold (const char *__restrict, char **__restrict);

long strtol (const char *__restrict, char **__restrict, int);
unsigned long strtoul (const char *__restrict, char **__restrict, int);
long long strtoll (const char *__restrict, char **__restrict, int);
unsigned long long strtoull (const char *__restrict, char **__restrict, int);
/*
 * libc++'s __bsd_locale_fallbacks.h includes <stdlib.h> (not <stdio.h>) and
 * calls vasprintf; the declaration lives in <stdio.h>, so expose it here for
 * C++ translation units that only see the fallback header.
 */
#if defined(__cplusplus)
int vasprintf(char **, const char *, __builtin_va_list);
#endif

long long strtoq (const char *, char **, int);
unsigned long long strtouq (const char *, char **, int);

/* POSIX.1-2008 locale-specific conversions. They use locale_t, which the visibility
 * block above requests only when the POSIX/XSI/BSD namespace is visible. */
#if __POSIX_VISIBLE || __XSI_VISIBLE || __BSD_VISIBLE
float strtof_l (const char *__restrict, char **__restrict, locale_t);
double strtod_l (const char *__restrict, char **__restrict, locale_t);
long double strtold_l (const char *__restrict, char **__restrict, locale_t);
long long strtoll_l (const char *__restrict, char **__restrict, int, locale_t);
unsigned long long strtoull_l (const char *__restrict, char **__restrict, int, locale_t);
#endif

int rand (void);
void srand (unsigned);

void *malloc (size_t) __noexcept;
void *calloc (size_t, size_t) __noexcept;
void *realloc (void *, size_t) __noexcept;
void *reallocarray (void *, size_t, size_t) __noexcept;
void free (void *) __noexcept;
void free_sized (void *, size_t) __noexcept;
void free_aligned_sized (void *, size_t, size_t) __noexcept;
void *aligned_alloc (size_t, size_t) __noexcept;

_Noreturn void abort (void);
int atexit (void (*) (void));
_Noreturn void exit (int);
_Noreturn void _Exit (int);
int at_quick_exit (void (*) (void));
_Noreturn void quick_exit (int);

char *getenv (const char *);

int system (const char *);

void *bsearch (const void *, const void *, size_t, size_t,
	int (*)(const void *, const void *));
void qsort (void *, size_t, size_t, int (*)(const void *, const void *));

int abs (int);
long labs (long);
long long llabs (long long);

div_t div (int, int);
ldiv_t ldiv (long, long);
lldiv_t lldiv (long long, long long);

int mblen (const char *, size_t);
int mbtowc (wchar_t *__restrict, const char *__restrict, size_t);
int wctomb (char *, wchar_t);
size_t mbstowcs (wchar_t *__restrict, const char *__restrict, size_t);
size_t wcstombs (char *__restrict, const wchar_t *__restrict, size_t);

#if __POSIX_VISIBLE || __XSI_VISIBLE || __BSD_VISIBLE
int posix_memalign (void **, size_t, size_t) __noexcept;
int rand_r (unsigned *);
char *realpath (const char *__restrict, char *__restrict);
#if defined(_GNU_SOURCE) || __BSD_VISIBLE
/* glibc spelling of realpath(path, NULL); exported by Raven libc and used by
 * GNU packages that test for the function at configure time. */
char *canonicalize_file_name (const char *);
#endif
int setenv (const char *, const char *, int);
int unsetenv (const char *);
int putenv (char *);
int mkstemp (char *);
int mkstemp64 (char *);
char *mkdtemp (char *);
int getsubopt (char **, char *const *, char **);
#endif

#if __XSI_VISIBLE || __BSD_VISIBLE
extern char *suboptarg;
/* FreeBSD/NetBSD <stdlib.h> (BSD-3-Clause) expose the legacy XSI name
 * generator; binutils' libiberty builds against it. */
char *mktemp (char *);
int mkostemp (char *, int);
int mkstemps (char *, int);
void srandom (unsigned);
char *initstate (unsigned, char *, size_t);
char *setstate (char *);
long random (void);
struct random_data {
	int32_t *fptr;
	int32_t *rptr;
	int32_t *state;
	int rand_type;
	int rand_deg;
	int rand_sep;
	int32_t *end_ptr;
};
int random_r (struct random_data *, int32_t *);
int srandom_r (unsigned, struct random_data *);
int initstate_r (unsigned, char *, size_t, struct random_data *);
int setstate_r (char *, struct random_data *);
long a64l (const char *);
char *l64a (long);
double drand48 (void);
double erand48 (unsigned short [3]);
long lrand48 (void);
long nrand48 (unsigned short [3]);
long mrand48 (void);
long jrand48 (unsigned short [3]);
void srand48 (long);
unsigned short *seed48 (unsigned short [3]);
void lcong48 (unsigned short [7]);
#endif

#if __POSIX_VISIBLE >= 202405 || __BSD_VISIBLE || defined(_GNU_SOURCE)
/* POSIX-2024 / GNU argument order: cmp(a, b, arg). CR-8. */
void qsort_r (void *, size_t, size_t,
	int (*)(const void *, const void *, void *), void *);
#endif

#if __BSD_VISIBLE
/* The GNU/Clang builtin keeps alloca usable in a C99 build without a declaration. */
#if defined(__GNUC__) && __GNUC__ >= 2
#undef alloca
#define alloca(sz) __builtin_alloca(sz)
#endif
#endif

#if __BSD_VISIBLE || defined(_GNU_SOURCE)
int getloadavg (double [], int);
#endif

#if __BSD_VISIBLE
int heapsort (void *, size_t, size_t,
	int (*)(const void *, const void *));
int mergesort (void *, size_t, size_t,
	int (*)(const void *, const void *));
int getenv_r (const char *, char *, size_t);
int clearenv (void);
/* FreeBSD/NetBSD <stdlib.h> (BSD-3-Clause): `getprogname` reads the
 * program-name store; the runtime symbol is already in libc.a. */
const char *getprogname (void);
/* FreeBSD <stdlib.h>: `rpmatch` matches the reply against the active
 * LC_MESSAGES YESEXPR/NOEXPR and returns 1, 0 or -1. */
int rpmatch (const char *);
/* FreeBSD <stdlib.h>: the historical name of `mktemp`. */
char *_mktemp (char *);
/* OpenBSD <stdlib.h>: make rand() reproducible from the seed. */
void srand_deterministic (unsigned);
void setprogname (const char *);
/* FreeBSD <stdlib.h> (BSD-3-Clause): the device-name lookups sudo's tty
 * helper uses; the symbols are already in libc.a. */
char *devname (dev_t, mode_t);
char *devname_r (dev_t, mode_t, char *, int);
char *fdevname (int);
char *fdevname_r (int, char *, int);
/* FreeBSD/OpenBSD <stdlib.h> (BSD-3-Clause): reallocate and zero the new
 * part; the symbol is already in libc.a (K621). */
void *recallocarray (void *, size_t, size_t, size_t);
/* FreeBSD/OpenBSD <stdlib.h> (BSD-3-Clause): reallocate and zero the new
 * part; the symbol is already in libc.a (K621). */
/* The exported `arc4random_buf` entry point (libressl uses it directly). */
void arc4random_buf (void *, size_t);
uint32_t arc4random (void);
void arc4random_stir (void);
/* OpenBSD/FreeBSD <stdlib.h> (BSD-3-Clause): the modulo-bias-free uniform
 * helper and the guaranteed wipe used by openssh, openntpd and opensmtpd.
 * OpenBSD's `__bounded__` annotation is dropped here because clang deletes
 * that cdefs macro. */
uint32_t arc4random_uniform (uint32_t);
void freezero (void *, size_t);
/* OpenBSD <stdlib.h> (ISC): allocate outside the cached/normal pool. The
 * backend without a concealed pool maps this to the same allocation path. */
void *malloc_conceal (size_t);
#endif

/*
 * POSIX.1-2024 adds secure_getenv (defect 922). The POSIX profile also lists the OpenBSD
 * strtonum extension under this header, so it is visible with the same CX feature set.
 */
#if __POSIX_VISIBLE >= 202405 || __XSI_VISIBLE || __BSD_VISIBLE
long long strtonum (const char *, long long, long long, const char **);
char *secure_getenv (const char *);
#endif

#if __XSI_VISIBLE || __BSD_VISIBLE || defined(_GNU_SOURCE)
char *ecvt (double, int, int *, int *);
char *fcvt (double, int, int *, int *);
char *gcvt (double, int, char *);
int ecvt_r (double, int, int *, int *, char *, size_t);
int fcvt_r (double, int, int *, int *, char *, size_t);
#endif

/*
 * Itanium C++ ABI (Z02); the function pointers are opaque words in the shell.
 *
 * GCC 14.2 libstdc++-v3/libsupc++/cxxabi.h:129/131 declares __cxa_atexit with
 * _GLIBCXX_NOTHROW, which is noexcept since C++11 and throw() before it. A C++ translation
 * unit that includes both headers must compile, and a redeclaration with a different
 * exception specification is ill-formed, so this declaration carries the same specification
 * in both languages. __cxa_finalize keeps the C++ ABI header's plain declaration
 * (cxxabi.h:135); clang++ rejects noexcept here once cxxabi.h follows.
 */
#if defined(__cplusplus)
#  if __cplusplus >= 201103L
#    define __RAVEN_CXA_NOTHROW noexcept
#  else
#    define __RAVEN_CXA_NOTHROW throw()
#  endif
#else
#  define __RAVEN_CXA_NOTHROW __attribute__((__nothrow__))
#endif

int __cxa_atexit (void (*) (void *), void *, void *) __RAVEN_CXA_NOTHROW;
void __cxa_finalize (void *);
int __cxa_thread_atexit_impl (void (*) (void *), void *, void *) __RAVEN_CXA_NOTHROW;

#undef __RAVEN_CXA_NOTHROW

#if __XSI_VISIBLE
int grantpt (int);
int unlockpt (int);
char *ptsname (int);
int ptsname_r (int, char *, size_t);
int posix_openpt (int);
#endif

#if __SOLARIS_VISIBLE
/* Solaris personality: the executable path pointer from the aux vector (A-sol-4). */
const char *getexecname (void);
#endif

__END_DECLS

#endif /* _STDLIB_H */

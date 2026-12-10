/* SPDX-License-Identifier: MIT
 * Copyright (c) 2005-2020 Rich Felker, et al.
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: derived from musl:include/unistd.h @ 7813e9119eb5fe681b6750b8a033a0490bca0941
 * (no per-file header upstream; covered by musl/COPYRIGHT; public header, notice kept under R-H6)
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
#ifndef	_UNISTD_H
#define	_UNISTD_H
#include <sys/cdefs.h>
#include <bits/sysconf.h>

__BEGIN_DECLS

#define STDIN_FILENO  0
#define STDOUT_FILENO 1
#define STDERR_FILENO 2

#define SEEK_SET 0
#define SEEK_CUR 1
#define SEEK_END 2
#define SEEK_DATA 3
#define SEEK_HOLE 4

#if __cplusplus >= 201103L
#define NULL nullptr
#elif defined(__cplusplus)
#define NULL 0L
#else
#define NULL ((void*)0)
#endif

#define __NEED_size_t
#define __NEED_ssize_t
#define __NEED_uid_t
#define __NEED_gid_t
#define __NEED_off_t
#define __NEED_pid_t
#define __NEED_intptr_t
#define __NEED_useconds_t

#include <bits/alltypes.h>

int pipe(int [2]);
int pipe2(int [2], int);
int close(int);
int posix_close(int, int);
int dup(int);
int dup2(int, int);
int dup3(int, int, int);
off_t lseek(int, off_t, int);
int fsync(int);
int fdatasync(int);

ssize_t read(int, void *, size_t);
ssize_t write(int, const void *, size_t);
ssize_t pread(int, void *, size_t, off_t);
ssize_t pwrite(int, const void *, size_t, off_t);

int chown(const char *, uid_t, gid_t);
int fchown(int, uid_t, gid_t);
int lchown(const char *, uid_t, gid_t);
int fchownat(int, const char *, uid_t, gid_t, int);

int link(const char *, const char *);
int linkat(int, const char *, int, const char *, int);
int symlink(const char *, const char *);
int symlinkat(const char *, int, const char *);
ssize_t readlink(const char *__restrict, char *__restrict, size_t);
ssize_t readlinkat(int, const char *__restrict, char *__restrict, size_t);
int unlink(const char *);
int unlinkat(int, const char *, int);
int rmdir(const char *);
int truncate(const char *, off_t);
int ftruncate(int, off_t);

#define F_OK 0
#define R_OK 4
#define W_OK 2
#define X_OK 1

int access(const char *, int);
int faccessat(int, const char *, int, int);

int chdir(const char *);
int fchdir(int);
char *getcwd(char *, size_t);

unsigned alarm(unsigned);
unsigned sleep(unsigned);
int pause(void);

pid_t fork(void);
pid_t _Fork(void);
int execve(const char *, char *const [], char *const []);
int execv(const char *, char *const []);
int execle(const char *, const char *, ...);
int execl(const char *, const char *, ...);
int execvp(const char *, char *const []);
int execlp(const char *, const char *, ...);
int fexecve(int, char *const [], char *const []);
_Noreturn void _exit(int);

pid_t getpid(void);
pid_t getppid(void);
pid_t getpgrp(void);
pid_t getpgid(pid_t);
int setpgid(pid_t, pid_t);
pid_t setsid(void);
pid_t getsid(pid_t);
char *ttyname(int);
int ttyname_r(int, char *, size_t);
int isatty(int);
pid_t tcgetpgrp(int);
int tcsetpgrp(int, pid_t);

uid_t getuid(void);
uid_t geteuid(void);
gid_t getgid(void);
gid_t getegid(void);
int getgroups(int, gid_t []);
int setuid(uid_t);
int seteuid(uid_t);
int setgid(gid_t);
int setegid(gid_t);

char *getlogin(void);
int setlogin(const char *);
int getlogin_r(char *, size_t);
int gethostname(char *, size_t);
char *ctermid(char *);

int getopt(int, char * const [], const char *);
extern char *optarg;
extern int optind, opterr, optopt;

long pathconf(const char *, int);
long fpathconf(int, int);
long sysconf(int);
size_t confstr(int, char *, size_t);

#if __XSI_VISIBLE || __BSD_VISIBLE
#define F_ULOCK 0
#define F_LOCK  1
#define F_TLOCK 2
#define F_TEST  3
int setreuid(uid_t, uid_t);
int setregid(gid_t, gid_t);
int lockf(int, int, off_t);
long gethostid(void);
int nice(int);
void sync(void);
pid_t setpgrp(void);
void swab(const void *__restrict, void *__restrict, ssize_t);
#endif

#if __BSD_VISIBLE \
 || (__XSI_VISIBLE && __XSI_VISIBLE+0 < 700)
int usleep(unsigned);
unsigned ualarm(unsigned, unsigned);
#endif

#if __POSIX_VISIBLE >= 202405 || __BSD_VISIBLE
int getentropy(void *, size_t);
#endif

#if __BSD_VISIBLE
#define L_SET 0
#define L_INCR 1
#define L_XTND 2
int brk(void *);
void *sbrk(intptr_t);
pid_t vfork(void);
int vhangup(void);
int chroot(const char *);
int pledge(const char *, const char *);
int getpagesize(void);
/* RavenBSD: `getdtablecount` is the OpenBSD BSD-3-Clause declaration
 * (include/unistd.h, donors.lock 4ce71f28); the pinned FreeBSD checkout
 * 133344405 does not carry it. */
int getdtablecount(void);
int getdtablesize(void);
int sethostname(const char *, size_t);
int getdomainname(char *, size_t);
int setdomainname(const char *, size_t);
int setgroups(size_t, const gid_t *);
int daemon(int, int);
void setusershell(void);
void endusershell(void);
char *getusershell(void);
int acct(const char *);
long syscall(long, ...);
int execvpe(const char *, char *const [], char *const []);
int issetugid(void);
extern int optreset;
int close_range(unsigned int, unsigned int, int);
#endif

#if __BSD_VISIBLE
extern char **environ;
int setresuid(uid_t, uid_t, uid_t);
int setresgid(gid_t, gid_t, gid_t);
int getresuid(uid_t *, uid_t *, uid_t *);
int getresgid(gid_t *, gid_t *, gid_t *);
char *get_current_dir_name(void);
int syncfs(int);
int euidaccess(const char *, int);
int eaccess(const char *, int);
ssize_t copy_file_range(int, off_t *, int, off_t *, size_t, unsigned);
int sync_file_range(int, off_t, off_t, unsigned);
pid_t gettid(void);
/* FreeBSD/NetBSD <unistd.h> (BSD-3-Clause): the obsolete getpass entry point
 * dropbear's CLI auth uses; the symbol is already in libc.a. */
char *getpass(const char *);
char *getpassphrase(const char *);
/* FreeBSD <unistd.h> (BSD-3-Clause): the crypt(3) entry point sudo's
 * password auth calls; the symbol is already in libc.a. */
char *crypt(const char *, const char *);
/* OpenBSD <unistd.h> (BSD-3-Clause): opensmtpd's lka.c password check.
 * The symbol is already in libc.a. */
int crypt_checkpass(const char *, const char *);
#endif

#define POSIX_CLOSE_RESTART     0

/* RavenBSD: these XSI/BSD spellings are part of the Raven POSIX profile and are visible under
 * _POSIX_C_SOURCE/_XOPEN_SOURCE as well as _DEFAULT_SOURCE. The 64-bit spellings alias the
 * native 64-bit off_t, so they share the same signatures. */
int chroot(const char *);
int daemon(int, int);
pid_t vfork(void);
void setusershell(void);
void endusershell(void);
long syscall(long, ...);
int execvpe(const char *, char *const [], char *const []);
int issetugid(void);
int setresuid(uid_t, uid_t, uid_t);
int setresgid(gid_t, gid_t, gid_t);
int getresuid(uid_t *, uid_t *, uid_t *);
int getresgid(gid_t *, gid_t *, gid_t *);
ssize_t copy_file_range(int, off_t *, int, off_t *, size_t, unsigned);
ssize_t pread64(int, void *, size_t, off_t);
ssize_t pwrite64(int, const void *, size_t, off_t);
off_t lseek64(int, off_t, int);
int truncate64(const char *, off_t);
int ftruncate64(int, off_t);

/*
 * RavenBSD: the option constants below are the header half of one standards/profile matrix; the
 * `sysconf` answers in raven-libc-platform/src/conf/sysconf.rs come from the same table and the
 * `sysconf_ut.rs` matrix test fails if the two disagree. An option is positive only when its
 * target path exists. `_XOPEN_ENH_I18N` is -1: collation and per-locale wide classification are
 * not implemented yet (locale audit L-01). `_XOPEN_UNIX` is -1: the System V IPC object calls
 * (semget/semop/shmget/shmat/msgget/msgsnd/msgrcv) have no provider and answer ENOSYS; FreeBSD
 * `include/unistd.h` makes the same claim (audit LC-21).
 */
#define _XOPEN_VERSION          700
#define _XOPEN_UNIX             -1
#define _XOPEN_ENH_I18N         -1

#define _POSIX_VERSION          202405L
#define _POSIX2_VERSION         _POSIX_VERSION

#define _POSIX_ADVISORY_INFO    _POSIX_VERSION
#define _POSIX_CHOWN_RESTRICTED 1
/* -1: no IPv6 endpoint; socket(AF_INET6, ...) reports EAFNOSUPPORT. */
#define _POSIX_IPV6             -1
#define _POSIX_JOB_CONTROL      1
#define _POSIX_MAPPED_FILES     _POSIX_VERSION
/* -1: no page-wiring backend; mlock/mlockall report ENOTSUP. */
#define _POSIX_MEMLOCK          -1
#define _POSIX_MEMLOCK_RANGE    -1
#define _POSIX_MEMORY_PROTECTION _POSIX_VERSION
/* -1: no message-queue server; mq_open reports ENOSYS. */
#define _POSIX_MESSAGE_PASSING  -1
#define _POSIX_FSYNC            _POSIX_VERSION
#define _POSIX_NO_TRUNC         1
/* -1: socket(SOCK_RAW, ...) has no backend and reports ESOCKTNOSUPPORT. */
#define _POSIX_RAW_SOCKETS      -1
/* -1: no working realtime-signal set; a queued signal is not held for sigtimedwait. */
#define _POSIX_REALTIME_SIGNALS -1
#define _POSIX_REGEXP           1
#define _POSIX_SAVED_IDS        1
#define _POSIX_SHELL            1
#define _POSIX_SPAWN            _POSIX_VERSION
#ifndef _POSIX_VDISABLE
#define _POSIX_VDISABLE         0xff
#endif

#define _POSIX_THREADS          _POSIX_VERSION
/* -1: the live kernel has no shared futex keys; *_setpshared(PTHREAD_PROCESS_SHARED) is ENOTSUP. */
#define _POSIX_THREAD_PROCESS_SHARED -1
#define _POSIX_THREAD_SAFE_FUNCTIONS _POSIX_VERSION
#define _POSIX_THREAD_ATTR_STACKADDR _POSIX_VERSION
#define _POSIX_THREAD_ATTR_STACKSIZE _POSIX_VERSION
/* -1: only SCHED_OTHER priority 0 is accepted; another policy/priority is ENOTSUP. */
#define _POSIX_THREAD_PRIORITY_SCHEDULING -1
/* -1: no per-thread CPU counter and no pthread_getcpuclockid target path. */
#define _POSIX_THREAD_CPUTIME   -1
#define _POSIX_TIMERS           _POSIX_VERSION
#define _POSIX_TIMEOUTS         _POSIX_VERSION
#define _POSIX_MONOTONIC_CLOCK  _POSIX_VERSION
#define _POSIX_CPUTIME          _POSIX_VERSION
#define _POSIX_CLOCK_SELECTION  _POSIX_VERSION
#define _POSIX_BARRIERS         _POSIX_VERSION
#define _POSIX_SPIN_LOCKS       _POSIX_VERSION
#define _POSIX_READER_WRITER_LOCKS _POSIX_VERSION
/* -1: no kernel asynchronous-I/O primitive; aio_read reports ENOSYS. */
#define _POSIX_ASYNCHRONOUS_IO  -1
/* -1: unnamed semaphores work, but sem_open/sem_close/sem_unlink report ENOSYS. */
#define _POSIX_SEMAPHORES       -1
#define _POSIX_SHARED_MEMORY_OBJECTS _POSIX_VERSION

#define _POSIX2_C_BIND          _POSIX_VERSION

#define _POSIX_V6_LP64_OFF64  1
#define _POSIX_V7_LP64_OFF64  1

#if __BSD_VISIBLE
void closefrom(int);
void setproctitle(const char *, ...) __printflike(1, 2);
#endif

extern char **environ;

__END_DECLS

#endif

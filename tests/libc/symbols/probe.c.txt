/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/* K602 link probe: every required package symbol must be in the libc archive. */
extern void fgetxattr(void);
extern void getxattr(void);
extern void lgetxattr(void);
extern void fsetxattr(void);
extern void setxattr(void);
extern void lsetxattr(void);
extern void flistxattr(void);
extern void listxattr(void);
extern void llistxattr(void);
extern void removexattr(void);
extern void lremovexattr(void);
extern void fremovexattr(void);
extern void utime(void);
extern void asctime_r(void);
extern void __assert_fail(void);
extern void fallocate(void);
extern void getprogname(void);
extern void _doprnt(void);
extern void setfsuid(void);
extern void fcntl(void);
extern void __libc_calloc(void);
extern void mincore(void);
extern void glob64(void);
extern void statx(void);
extern void getloadavg(void);
extern void getrandom(void);
extern void pthread_mutex_destroy(void);
extern void flock(void);
extern void __fseterr(void);
extern void asprintf(void);
extern void vasprintf(void);
extern void crypt_checkpass(void);
extern void sysinfo(void);

static void *const symbols[] __attribute__((used)) = {
    (void *)fgetxattr, (void *)getxattr, (void *)lgetxattr,
    (void *)fsetxattr, (void *)setxattr, (void *)lsetxattr,
    (void *)flistxattr, (void *)listxattr, (void *)llistxattr,
    (void *)removexattr, (void *)lremovexattr, (void *)fremovexattr,
    (void *)utime, (void *)asctime_r, (void *)__assert_fail,
    (void *)fallocate, (void *)getprogname, (void *)_doprnt,
    (void *)setfsuid, (void *)fcntl, (void *)__libc_calloc,
    (void *)mincore, (void *)glob64, (void *)statx,
    (void *)getloadavg, (void *)getrandom, (void *)pthread_mutex_destroy,
    (void *)flock, (void *)__fseterr, (void *)asprintf,
    (void *)vasprintf, (void *)crypt_checkpass, (void *)sysinfo,
};

int main(void) {
    for (unsigned i = 0; i < sizeof(symbols) / sizeof(symbols[0]); i++) {
        if (symbols[i] == (void *)0) {
            return 1;
        }
    }
    return 0;
}

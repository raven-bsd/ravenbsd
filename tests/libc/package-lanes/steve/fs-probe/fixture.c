/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* K600-122: exact errno probe for the four K600-123 seed7 libc gaps:
 * open(O_DIRECTORY), utime/utimensat/utimes, lchown and fstat(0). */

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <unistd.h>
#include <utime.h>

static void report(const char *name, int rc) {
    printf("%s=%d\n", name, rc < 0 ? errno : 0);
}

int main(void) {
    int rc;
    int fd;

    errno = 0;
    fd = open("/tmp", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    report("DIRECTORY", fd);
    if (fd >= 0) close(fd);

    errno = 0;
    fd = open("/tmp", O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW | O_NOCTTY | O_NONBLOCK);
    report("DIRECTORY_TAR", fd);
    if (fd >= 0) close(fd);

    unlink("/tmp/fsprobe");
    fd = open("/tmp/fsprobe", O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd < 0) {
        printf("CREATE=%d\n", errno);
        return 1;
    }
    if (write(fd, "x", 1) != 1) {
        printf("WRITE=%d\n", errno);
    }
    close(fd);

    struct utimbuf ub;
    ub.actime = 1000000000;
    ub.modtime = 1000000001;
    errno = 0;
    rc = utime("/tmp/fsprobe", &ub);
    report("UTIME", rc);

    struct timespec ts[2];
    ts[0].tv_sec = 1000000002;
    ts[0].tv_nsec = 0;
    ts[1].tv_sec = 1000000003;
    ts[1].tv_nsec = 0;
    errno = 0;
    rc = utimensat(AT_FDCWD, "/tmp/fsprobe", ts, 0);
    report("UTIMENSAT", rc);

    struct timeval tv[2];
    tv[0].tv_sec = 1000000004;
    tv[0].tv_usec = 0;
    tv[1].tv_sec = 1000000005;
    tv[1].tv_usec = 0;
    errno = 0;
    rc = utimes("/tmp/fsprobe", tv);
    report("UTIMES", rc);

    unlink("/tmp/sl");
    if (symlink("/tmp/fsprobe", "/tmp/sl") != 0) {
        printf("SYMLINK=%d\n", errno);
    }
    errno = 0;
    rc = lchown("/tmp/sl", 0, 0);
    report("LCHOWN", rc);

    struct stat st;
    errno = 0;
    rc = stat("/tmp/fsprobe", &st);
    printf("STAT_TIMES=%d atime=%ld mtime=%ld\n", rc < 0 ? errno : 0,
           rc == 0 ? (long)st.st_atime : -1L,
           rc == 0 ? (long)st.st_mtime : -1L);

    errno = 0;
    int dfd = open("/tmp", O_RDONLY | O_DIRECTORY);
    int cfd = dfd < 0 ? -1 : openat(dfd, "fsprobe", O_RDONLY);
    printf("OPENAT_DIRFD=%d rc=%d\n", dfd < 0 ? errno : 0, cfd < 0 ? errno : 0);
    if (cfd >= 0) close(cfd);
    if (dfd >= 0) close(dfd);

    errno = 0;
    rc = fstat(0, &st);
    printf("FSTAT0=%d", rc < 0 ? errno : 0);
    if (rc == 0) printf(" mode=%o", (unsigned)st.st_mode);
    printf("\n");

    fd = open("/tmp/fsprobe", O_RDONLY);
    errno = 0;
    rc = fstat(fd, &st);
    printf("FSTATFILE=%d", rc < 0 ? errno : 0);
    if (rc == 0) printf(" mode=%o", (unsigned)st.st_mode);
    printf("\n");
    if (fd >= 0) close(fd);

    printf("PROBE=DONE\n");
    return 0;
}

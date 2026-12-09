/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/*
 * S963 posix_fallocate on-target client.
 *
 * Exercises the libc ABI on a writable ramfs file: argument validation, a range that needs
 * extension, the existing-prefix/zero-fill content contract, and the no-shrink rule for a
 * range that is already inside the file. Every line is a hard assertion; a failure exits 1.
 */

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int failures;

static void fail(const char *what, long got)
{
	printf("posix-fallocate: FAIL %s got=%ld errno=%d\n", what, got, errno);
	failures++;
}

static int expect_error(const char *what, int fd, off_t offset, off_t len,
    int expected)
{
	int result;

	errno = 0;
	result = posix_fallocate(fd, offset, len);
	if (result != -1 || errno != expected) {
		printf("posix-fallocate: FAIL %s result=%d errno=%d expected=%d\n",
		    what, result, errno, expected);
		failures++;
	}
	return result;
}

static void expect_size(const char *what, int fd, off_t expected)
{
	struct stat st;

	if (fstat(fd, &st) != 0) {
		fail(what, -1);
		return;
	}
	if (st.st_size != expected)
		fail(what, st.st_size);
}

int main(void)
{
	const char *path = "/tmp/posix-fallocate.dat";
	const size_t size = 4096;
	char buffer[4096];
	struct stat st;
	ssize_t count;
	int reader;
	int fd;
	size_t index;

	printf("posix-fallocate: start\n");

	(void)unlink(path);
	fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0644);
	if (fd < 0) {
		fail("open", fd);
		return 1;
	}
	if (write(fd, "hello", 5) != 5) {
		fail("write", -1);
		(void)close(fd);
		return 1;
	}

	/* Validation precedes the descriptor lookup. */
	expect_error("negative offset", fd, -1, 10, EINVAL);
	expect_error("zero length", fd, 0, 0, EINVAL);
	expect_error("negative length", fd, 0, -1, EINVAL);
	expect_error("bad descriptor", -1, 0, 10, EBADF);

	reader = open(path, O_RDONLY);
	if (reader < 0)
		fail("open read-only", reader);
	else {
		expect_error("read-only descriptor", reader, 0, 10, EBADF);
		(void)close(reader);
	}

	/* 5 bytes to one block: the file grows and the new bytes read as zeros. */
	if (posix_fallocate(fd, 0, (off_t)size) != 0) {
		fail("extend", -1);
		(void)close(fd);
		return 1;
	}
	if (fstat(fd, &st) != 0) {
		fail("fstat", -1);
	} else if (st.st_size != (off_t)size) {
		fail("size", st.st_size);
	}
	if (lseek(fd, 0, SEEK_SET) != 0) {
		fail("seek", -1);
	} else {
		count = read(fd, buffer, sizeof(buffer));
		if (count != (ssize_t)size) {
			fail("read", count);
		} else {
			if (memcmp(buffer, "hello", 5) != 0)
				fail("existing prefix", 0);
			for (index = 5; index < size; index++) {
				if (buffer[index] != 0) {
					fail("new range zero", (long)index);
					break;
				}
			}
		}
	}

	/* A range inside the file is a no-op and must not shrink it. */
	if (posix_fallocate(fd, 0, 10) != 0)
		fail("inside range", -1);
	else
		expect_size("inside range size", fd, (off_t)size);

	/* A range that starts at EOF extends from there. */
	if (posix_fallocate(fd, (off_t)size, 16) != 0)
		fail("tail range", -1);
	else
		expect_size("tail range size", fd, (off_t)(size + 16));

	(void)close(fd);
	(void)unlink(path);

	if (failures != 0) {
		printf("posix-fallocate: FAIL %d\n", failures);
		return 1;
	}
	printf("posix-fallocate: done\n");
	return 0;
}

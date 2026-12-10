/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/*
 * S882 secure-execution probe. It is linked statically so it always runs libc's own start
 * path, and started twice by the fixture: once as a setuid image (AT_SECURE=1) and once as an
 * ordinary image (AT_SECURE=0). It asserts the three acceptance clauses through the public C
 * ABI: `getauxval(AT_SECURE)` reports the captured value (R01), `secure_getenv` denies only the
 * secure process while `getenv` keeps ordinary semantics (R02), and mutating the environment
 * never changes the captured state (R03). A failed assertion is a nonzero exit status.
 */

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>

#define TAG "S882_TAG"
#define VALUE "visible"

static const char *show(const char *value)
{
	return value != NULL ? value : "null";
}

int main(int argc, char **argv)
{
	const char *label = argc > 1 ? argv[1] : "child";
	const char *plain = getenv(TAG);
	const char *guarded = secure_getenv(TAG);
	unsigned long secure = getauxval(AT_SECURE);
	int ok = 1;

	printf("s882: %s at_secure=%lu getenv=%s secure_getenv=%s\n",
	    label, secure, show(plain), show(guarded));

	/* R02: getenv is the ordinary API; secure_getenv is the guarded one. */
	if (plain == NULL || strcmp(plain, VALUE) != 0)
		ok = 0;
	if (secure != 0) {
		if (guarded != NULL)
			ok = 0;
	} else if (guarded == NULL || strcmp(guarded, VALUE) != 0) {
		ok = 0;
	}

	if (setenv(TAG, "changed", 1) != 0) {
		printf("s882: %s setenv=fail errno=%d\n", label, errno);
		return 2;
	}
	guarded = secure_getenv(TAG);
	plain = getenv(TAG);
	printf("s882: %s after_set at_secure=%lu getenv=%s secure_getenv=%s\n",
	    label, getauxval(AT_SECURE), show(plain), show(guarded));
	if (plain == NULL || strcmp(plain, "changed") != 0)
		ok = 0;
	if (secure != 0) {
		if (guarded != NULL)
			ok = 0;
	} else if (guarded == NULL || strcmp(guarded, "changed") != 0) {
		ok = 0;
	}
	if (getauxval(AT_SECURE) != secure)
		ok = 0;

	if (unsetenv(TAG) != 0) {
		printf("s882: %s unsetenv=fail errno=%d\n", label, errno);
		return 3;
	}
	printf("s882: %s after_unset at_secure=%lu getenv=%s\n",
	    label, getauxval(AT_SECURE), show(getenv(TAG)));
	if (getenv(TAG) != NULL)
		ok = 0;
	if (getauxval(AT_SECURE) != secure)
		ok = 0;

	return ok ? 0 : 1;
}

/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* K600-135: the static libcrypto start probe. It isolates the OpenSSL static initialisation
 * from the OpenSSH program code: the /usr/bin/ssh and /usr/bin/ssh-keygen page faults happen before
 * their first output, and both link this library statically. */

#include <openssl/crypto.h>
#include <openssl/rand.h>
#include <stdio.h>

int main(void) {
    printf("k135ossl version=%s\n", OpenSSL_version(OPENSSL_VERSION));
    printf("k135ossl rand=%d\n", RAND_status());
    return 0;
}

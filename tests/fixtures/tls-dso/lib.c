/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K600-TLS-DSO shared object: one general-dynamic TLS variable defined here and accessed
 * only from this object. The accessors are the ruby shape: libruby's own code takes the
 * general-dynamic path through __tls_get_addr on its first TLS access.
 */

__thread long dso_tls_value = 0x1122334455667788L;

long *dso_tls_address(void)
{
    return &dso_tls_value;
}

long dso_tls_get(void)
{
    return dso_tls_value;
}

void dso_tls_set(long value)
{
    dso_tls_value = value;
}

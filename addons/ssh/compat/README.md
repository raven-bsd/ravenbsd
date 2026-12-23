# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

# OpenSSH portability patches

`sshd.c` uses the ordinary stream protocol returned by `getaddrinfo` and
OpenSSH has no listener option to select `IPPROTO_MPTCP`. `sshd.mk` adds
`sshd_listener.h` only to `sshd.o`, where the only `socket` call is in
`listen_on_addrs`. The server can accept MPTCP and plain IPv4 TCP on the
same port. The client, forwarding sockets and SSH authentication are unchanged.

Failover requires a client that requests MPTCP at connect time, accepts
the alternate address and completes MP_JOIN before the first path fails.
Plain TCP remains on its original path. `sshd_listener_ut.c` checks protocol
selection with a local socket stub.

Rules for any patch added here:

* One patch per upstream file and reason; never touch SSH protocol, cipher suites, KEX, key
  formats or crypto.
* Prefer a configure feature selection or a sysroot/build workaround before a source patch.
* Keep the vendored `addons/ssh/openssh/` tree unmodified; the only exception so far is the
  exclusion of the upstream `regress/` test tree (including its private-key fixtures) for GitHub
  push protection, recorded in `PROVENANCE.toml` and `.provenance-ignore`.

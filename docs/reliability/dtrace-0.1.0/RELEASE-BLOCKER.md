# Release qualification blocker

SPDX-License-Identifier: BSD-3-Clause
Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

## Result

Update: the supplied R07 loader fix has been integrated and retested. See
[R07-RETEST.md](R07-RETEST.md) for the fresh image and remaining fault; this document
below retains the original pre-R07 reproduction and differential.

Candidate `472420d9a` passes full `make check` (14,284 tests, three skipped), the
real held/completed disk request and mapped/failed/joined pager cases. The disk-chain
completed case also passed on AArch64, x86-64 TCG/1 and x86-64 KVM/4. These remain
development qualification, **not full acceptance or publication**.

The actual clean `0.1.0-ufs` image builds after staging its documented uutils, TLS,
SSH, filetransfer, disk-tools and modern-admin prerequisites. The unchanged release
gate fails during SSH host-key setup:

```text
sh tests/boot/0.1.0-ufs-gate/run.sh --arch x86_64 --accel kvm --smp 2 \
  --out /tmp/opencode/dtrace-release-kvm2-prereqs
```

`/bin/ssh-keygen` is killed by a user page fault at `0x400000597970`, with `err=0x6`,
immediately after loading `libcrypto.so.3` and `libc.so.1`. The gate rejects the fault
after the raw console log has reached a root shell prompt. The gate does not complete
its session/SSH acceptance assertions. Its budget and forbidden-line assertions were
not changed; do not describe this as an inability to reach the console login.

## Differential control

A separate clean shared clone was checked out at the exact authorized base,
`de1f81931e1687009f70737c96946256d7584690`. In that clone:

```text
cargo xtask build kernel --arch x86_64 --release
```

Only `/raven/kernel.elf` was replaced in a disposable copy of the candidate ESP using
`mcopy` at GPT ESP offset 1048576. The loader, boot configuration, initfs and source
root payload were retained. Running the same unchanged KVM/2 gate on this copy again
killed `/bin/ssh-keygen` at `0x400000597970`, `err=0x6`.

This rules out a dependency on the new DTrace **kernel hooks** for this reproduction.
It is **not** a claim that a separately built complete R06 release image passes or fails:
the differential deliberately retains candidate userspace. There has been no speculative
VM, loader, allocator, VFS or SSH fix.

The adjacent serial logs, manifests and differential hashes preserve both legs.
The source root disk is copied by the gate for each run; no owner's existing release
disk or integration checkout was modified.

## Required follow-up

Resolve or provide independently qualified release-payload/build provenance for this
host-key setup failure, then repeat the original release gates and the same-installed-image
off/armed boot experiment. Remaining service-selection/concurrency/cancellation, full
acceptance runner/mutations, all architecture cells, reviewer acceptance and verified
merge are still open. Do not report DONE from the green unit or controlled-guest subset.

# DTrace 0.1.0 implementation evidence — in progress

SPDX-License-Identifier: BSD-3-Clause
Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

Authorized base: `de1f81931e1687009f70737c96946256d7584690` (`reviewer/R06`).
Single serial implementation session; no parallel implementation workers.

This is **not acceptance, publication or DONE**. Release-image paired boots, all matrix
cells, negative mutations, independent acceptance and integration remain required.
The supplied R07 loader fix is integrated; [R07-RETEST.md](R07-RETEST.md) records
the green integrated checks and still-failing release gate on the newly built loader.
See [RELEASE-BLOCKER.md](RELEASE-BLOCKER.md) for the actual clean-image KVM/2 failure
and controlled R06-kernel differential. Do not equate that differential with a full
baseline-userspace image qualification.

## Observed checks

* Targeted host suite: 226 passed, zero skipped.
* First full `make check`: 14,284 host tests passed, three skipped; failed lint/provenance
  jobs were corrected (bounded arithmetic, indexing, document header and host `no_std`).
  Full rerun passed every job: guard, formatting, host/kernel/user/loader Clippy,
  host/doc tests, profiles, provenance, frozen writes and docs. The rerun again passed
  14,284 host tests with three skipped.
* Four-CPU native control fixtures on x86-64/AArch64 passed, including ownership,
  non-root denial, stale generation, bounded reads, overflow and copyout-loss accounting.
* All five existing x86-64 DTrace cases passed: ring, user CLI, K658 entry, K659 thread
  filter and K660 return/overflow.
* Real RAM-block held and completed UFS/VFS reads passed.
* Real disk held/completed reads passed through production PCI/devd/virtio-blk, blockd,
  VFS and fixture UFS. Completed trace proves receive/handler TID handoff and matching
  client return; held trace ends with positive park evidence before release.
* Managed provider pager mapped real UFS bytes after reply. Removing the held client VMA
  before supply produced successful IPC then failed map, with no fabricated errno.
* Joined managed fault passed: two real pager nodes, one owner CALL, join branch and
  positive joiner park; both threads independently verified the bytes after release.
* Host verifier checks the actual CLI reports and rejects event removal and missing-footer
  derivatives as lossy/incomplete rather than clean outstanding waits.

Raw serial logs, decoded reports and SHA-256 manifest accompany this file. These are
development-run observations, not an assertion that later commits have identical evidence.

## Build dependency notes

The clone initially lacked staged uutils binaries. Investigation of the `--locked` failure
identified the new transitive `raven-scheme` → `raven-dtrace-core` dependency. The uutils and
brush lockfiles now record that dependency. Offline resolution also restored the missing
existing `raven-scheme` → `raven-pager` entry in uutils' lockfile; no registry versions
were updated.
Before identifying it, qualified unchanged staging (and missing AArch64 brush) was copied
from the clean authorized R06 checkout `/tmp/opencode/vf03`; existing different candidate
artifacts were retained. `qualified-staging.sha256` records that temporary reuse. Rebuild
the uutils/brush staging from the candidate before final release qualification.
Candidate-native services and kernel are built from this branch, not copied from the
integration checkout.

The x86-64 uutils rebuild subsequently passed with the reconciled lockfile. Regression
passes include `maps-admit`, `maps-lifetime`, `pager-join-generation`, `pager-sync-batch`,
`s890-pager-contract`, `mmap-rights`, `mmap-atomic`, AArch64 `maps-identity-arm` and the
legacy AArch64 DTrace ring. `pager-write-revoke` failed once at its post-exit registry
assertion and passed an unchanged repeat; do not hide that intermittent result.
The unchanged `pager-lifetime` case first lacked its externally staged disk, then timed
out because its default CPU provides no qualified entropy (`svcd: ... unavailable`).
`maps-lifetime` passed the adopted R06 lifetime route; the old case is not claimed green.

Final dependency refinement: `raven-scheme` includes the shared scalar `capture_abi.rs`
directly, as the kernel already does for shared policy. It no longer links
`raven-dtrace-core`. The temporary new core entries in brush/uutils lockfiles were removed;
the existing missing uutils pager dependency remains reconciled. This avoids unnecessary
standalone-workspace lockfile churn. Targeted host tests still pass all 226 cases.

The first release gate correctly rejected the dirty development tree. Re-run it only on
a clean committed candidate; never disable the clean-tree check.

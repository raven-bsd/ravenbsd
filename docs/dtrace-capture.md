# Native request capture

SPDX-License-Identifier: BSD-3-Clause
Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

Native `dtrace capture` records bounded metadata, not payloads. It extends the existing
DTrace provider and ring bank; legacy syscall probes retain their existing selectors.
It is not a D interpreter, dynamic-probe facility or hardware completion tracer.

## Live use

Run as root, before triggering the operation:

```text
dtrace capture --pid 42 --seconds 10
dtrace capture --pid 42 --follow --seconds 10 --serial
dtrace capture --service file --seconds 10
```

`--follow` selects direct children, not arbitrary descendants. Service selection resolves
the current root-owned canonical scheme owner: `file`, `ufs`, `block`, `disk` or `initfs`.
Nested selected requests carry private kernel parent/root tags regardless of application
`TRACE_SET` values. Collection does not grant access to target handles or file data.
Only one live/boot/legacy capture may own the native ring bank at a time.

Capture durations are 1–60 seconds (default 10). Serial output is bounded `DTR1 BEGIN`,
`DTR1 EV` and `DTR1 END` framing with CRCs. Keep the complete serial log, including the
footer and its independent loss counters. Exit status 3 denotes a lossy capture.

On the host:

```sh
cargo run -q -p raven-dtrace -- report serial.log
```

Reports distinguish observed parks, readiness, resumed work, root completion, cancellation,
process exit, incomplete transport and clipped histories. A missing reply alone does not
prove a hang. A park age is measured against the sealed cutoff, not the report time.
Loss or incomplete coverage prevents a definitive outstanding-wait diagnosis.

## Early capture

Add `dtrace=boot-fs` or `dtrace=boot-fs,N` to the kernel command line, with `N` in 1–60.
The kernel starts a bounded serial collector before `/init`. The default duration is 10
seconds. This is a boot option on the same installed image, not a tracing-only image.
Missing settings create no collector; invalid/duplicate settings disable capture.

## Recorded boundaries

* Native syscall entry/result, IPC queue/receive/actual handler/terminal result.
* Scheduler park, successful ready transition and resume, with wait identity.
* Managed pager operation, original state branch and actual map/writeback outcome.
* Block service device-call start/result, separate from IPC reply encoding.
* Canonical role registration, selected process exit and boot marker.

`pager:end mapped` follows the actual mapping result. A successful provider reply can still
produce a failed map, with no fabricated errno. `block:end` reports `Device`'s result; it
does not claim physical-media, virtqueue or interrupt completion. `disk:` is ordinary
correlated IPC.

The eight existing 4096-slot rings remain the storage bound. V1 records are 88-byte
little-endian metadata inside existing 136-byte slots. Raw selector `0x97` provides
versioned begin/read/info/seal/end and validated local bind/unbind/block annotations.
The INFO layout is 280 bytes. Old kernels return `ENOSYS`; there is no legacy fallback.

## Server integration

`Server::dispatch` binds on the thread doing the work and unbinds through RAII on success,
handler error, defer and transport failure. A manually dispatched worker can call
`request_trace_scope` there; never carry the scope across threads. Binding requires a live
caller-owned `SchemeRequest`, not a user-provided trace ID. Diagnostic errors do not
replace application results.

## Reproducible fixture checks

The fixture UFS server uses the production `UfsView`/`FsHandler` and provider registration.
Only its shared hold barrier and dispatch handoff are test-only. Production VFS, blockd,
PCI services and virtio-blk remain unchanged.

```sh
cargo xtask qtest --case dtrace-request-storage-disk-held --arch x86_64
python3 tests/fixtures/dtrace-request/verify.py \
  build/qtest/dtrace-request-storage-disk-held.log --disk
cargo xtask qtest --case dtrace-request-storage-disk --arch x86_64
python3 tests/fixtures/dtrace-request/verify.py \
  build/qtest/dtrace-request-storage-disk.log --completed --disk
cargo xtask qtest --case dtrace-request-pager --arch x86_64
python3 tests/fixtures/dtrace-request/verify.py \
  build/qtest/dtrace-request-pager.log --completed --disk --pager
cargo xtask qtest --case dtrace-request-pager-failed --arch x86_64
python3 tests/fixtures/dtrace-request/verify.py \
  build/qtest/dtrace-request-pager-failed.log --completed --disk --pager --failed
cargo xtask qtest --case dtrace-request-pager-joined --arch x86_64
python3 tests/fixtures/dtrace-request/verify.py \
  build/qtest/dtrace-request-pager-joined.log --completed --disk --pager --joined
```

The verifier also removes a real event and removes the footer in disposable logs, requiring
lossy/incomplete reports rather than a false clean wait. RAM-block cases remain separately
named and are not substitutes for the disk chain. These checks do not replace full release
boot, pager regressions, review or verified publication.

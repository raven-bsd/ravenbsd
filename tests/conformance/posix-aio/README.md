<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->
# POSIX AIO conformance (S966)

`posix-aio-conformance.rs` asserts the POSIX AIO contract on the release image. The shared runner
in `../harness/runner.py` builds the probe, overlays it as a one-shot service, boots the image and
maps the rows to an exit status.

## Rows

| Row | Contract asserted |
|---|---|
| `write-read-back` | `aio_write` queues, `aio_suspend` waits, `aio_error` is 0 and `aio_return` the byte count; the `aio_read` returns the same bytes |
| `completion-order` | two queued writes complete independently; `aio_suspend` returns when one is done and both return values match their own records |
| `cancel` | `aio_cancel` reports `AIO_CANCELED`, `AIO_NOTCANCELED` or `AIO_ALLDONE`, and the block state matches the answer; a completed block is `AIO_ALLDONE`; a bad fd is `EBADF` |
| `suspend-timeout` | an empty pipe leaves a read pending; a 50 ms `aio_suspend` returns `EAGAIN`; the write unblocks the worker and the read completes |
| `submit-errors` | bad descriptor `EBADF`, bad fsync op `EINVAL`, unsupported notification `EINVAL`, negative list count `EINVAL`, null list `EFAULT`, null block `EINVAL` |
| `fsync` | `aio_fsync(O_SYNC)` and `aio_fsync(O_DSYNC)` queue, complete with error 0 and return 0 |
| `accepted-file` | a queued read survives the caller closing and reusing the descriptor number; the result comes from the accepted file, not the reused number |
| `listio` | `lio_listio(LIO_WAIT)` queues every entry, waits for all of them and returns 0; both writes complete with their own counts and read back |
| `two-processes` | two forked children each run an independent write/read-back cycle and exit 0 |
| `submit-result` | `aio_write` returns 0 for a valid request |

## Controlled mutation

`stub-accepted` -- the probe expects the old stub answer (`-1`/`ENOSYS`) from `aio_write`. The
correct product queues the request, so `submit-result` turns red.

## Donor map

FreeBSD `133344405f532bd54ff3629a77d4c4e062f01fdb` (BSD-2-Clause) and musl
`7813e9119eb5fe681b6750b8a033a0490bca0941` (MIT).

| Topic | BSD file/licence | Existing Raven code | Optional reference | Decision |
|---|---|---|---|---|
| submit validation and completion errors | FreeBSD `sys/kern/vfs_aio.c` `aio_aqueue` (BSD-2) | `raven-libc-ipc/src/aio.rs` policy; `raven-libc/src/compat/aio_*.rs` shell | none | port: `__ret=-1`, `__err` = error or `EINPROGRESS`, `EAGAIN`/`EINVAL`/`EBADF` |
| cancel result words | FreeBSD `sys/kern/vfs_aio.c` `sys_aio_cancel` (BSD-2) | new engine | none | port: `AIO_CANCELED`/`AIO_NOTCANCELED`/`AIO_ALLDONE`, `EBADF` for a bad fd |
| suspend timeout | FreeBSD `sys/kern/vfs_aio.c` `kern_aio_suspend` (BSD-2) | new engine | none | port: `EINVAL` for a bad timespec/list, `EAGAIN` on timeout, `0` for a completed list |
| worker completion and wake | musl `src/aio/aio.c`, `src/aio/aio_suspend.c` (MIT) | pthread/futex seam | none | port: one detached worker per request, completion state in the block, process-wide futex wake |

No donor expression is copied; the probe asserts observable errors, return values and bytes.

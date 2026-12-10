# S965 POSIX message queues

SPDX-License-Identifier: BSD-3-Clause
Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

This directory is the table-driven S965 row set for the shared S172 conformance harness. It
builds one `no_std` Rust probe against the Raven libc, stages it as a one-shot svcd service over
the release initfs, and runs it under QEMU.

## Rows

- `open-create` - `mq_open` creates the named queue, initialises its attributes and round-trips
  one message with priority.
- `attr-defaults` - `O_CREAT` without a `struct mq_attr` uses the donor defaults (10 messages,
  1024 bytes).
- `open-excl` - `O_CREAT|O_EXCL` returns `EEXIST`; `O_CREAT` opens the existing queue.
- `open-missing` - an absent name without `O_CREAT` is `ENOENT`.
- `name-invalid` - a name without the leading slash, an embedded slash and `/.` are `EINVAL`.
- `attr-limits` - zero/oversized `mq_maxmsg` and `mq_msgsize` are `EINVAL`.
- `msgsize` - oversized send and an undersized receive buffer are `EMSGSIZE`; priority 32 is
  `EINVAL`.
- `priority-order` - higher priority is received first; equal priority is FIFO.
- `full-queue` - a full non-blocking queue returns `EAGAIN`, attributes report `mq_curmsgs`,
  and a receive frees one slot.
- `timeout` - `mq_timedreceive` on an empty queue returns `ETIMEDOUT` after the absolute
  deadline.
- `unlink` - the name disappears, a reopen is `ENOENT`, and the already-open descriptor keeps
  working.
- `bad-descriptor` - an unknown `mqd_t` is `EBADF` on getattr/send/close.
- `two-process` - a forked producer sends to a queue opened separately in the parent; the
  blocked parent receives the exact bytes and priority after the child writes.
- `same-process-opens` - two open descriptions of one queue in one process see the same
  `mq_curmsgs` and the message sent through one is received through the other.
- `notify` - a `SIGEV_SIGNAL` registration is exclusive (`EBUSY`), fires once on the enqueue,
  and a `SIGEV_NONE` registration consumes the transition without a signal.

## Mutations

`mutations.tsv` names two controlled mutations: `priority-lifo` expects the lowest priority
first, and `ignore-full` expects a full non-blocking queue to accept another message. Against
the correct product both rows turn red, which is the negative check.

## Run

```sh
timeout 900 sh tests/conformance/posix-mq/run.sh
```

## Donor map

- FreeBSD `sys/kern/uipc_mqueue.c` (`kern_kmq_open`, `mqueue_send`/`_mqueue_send`,
  `mqueue_receive`/`_mqueue_recv`, `kern_kmq_setattr`, `sys_kmq_unlink`), BSD-2-Clause, and
  `sys/sys/mqueue.h` for `struct mq_attr`.
- POSIX `mq_open(2)`, `mq_send(2)`, `mq_receive(2)`, `mq_setattr(2)`, `mq_unlink(2)`.

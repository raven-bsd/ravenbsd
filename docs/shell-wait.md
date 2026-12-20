<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Shell child wait

On RavenBSD, Brush gives each native child to one Tokio blocking-pool task when
the job future is first polled. This keeps a fast pipeline leader's process
group available until the other stages join. The task calls `Child::wait_with_output`.
The shell keeps the task's result in the job future. This also covers the child
launched by the `exec` builtin. Each pending wait occupies one blocking worker;
other jobs can continue on the async workers.

The standard library waits for that PID and retries interrupted calls. The libc
`waitpid` path uses `PROC_WAIT6`. The kernel checks for a queued status before
sleeping, then checks again under the child wait-queue lock. An exit at either
point is observable even if the child has already sent its notification.

Keep `poll_for_stopped_child` and `poll_for_stopped_children` disabled on
RavenBSD. Historically a separate stop poll through `PROC_WAIT_EX` could reap
a fast child's exit before its owner and cause `ECHILD` (K171). Job-control
stop polling remains on the other platforms.

The bounded `shell-wait` qtest runs `uname -a`, `true`, `hostname`, `svcctl` and a five-iteration
loop, checks their output and forbids `No child process`, `i/o error`, `ECHILD` and
`process: child exited` noise.

`brush-wait-aarch64` compares an idle prompt and foreground waits of 3 and
30 seconds. The child reads the parent’s switch counters at the endpoints.
The same case checks terminal ownership, exit races, interrupted waits,
pipeline and signal status, `exec`, and concurrent jobs with bare `wait`.

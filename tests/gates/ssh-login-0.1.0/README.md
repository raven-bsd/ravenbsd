<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# K700 0.1.0 SSH login gate

The 0.1.0 release gate for a real host OpenSSH login to the guest. It is test-only: no kernel,
sshd, add-on or profile behaviour is changed here.

## Run

```sh
timeout 600 sh tests/gates/ssh-login-0.1.0/run.sh --arch x86_64 --accel kvm --smp 2
timeout 600 sh tests/gates/ssh-login-0.1.0/run.sh --arch x86_64 --accel kvm --smp 4
timeout 600 sh tests/gates/ssh-login-0.1.0/run.sh --arch x86_64 --accel tcg --smp 4
```

`run.sh` builds the `release` profile image with `cargo xtask image` unless `--image PATH` names a
prebuilt image. It boots the image with QEMU user networking, a host-forwarded port and the
requested CPU count, reads the svcd boot report for the `sshd` service readiness (`svcd: sshd up`),
runs the host `ssh` client with the marker command `echo S85K-SSH-LOGIN-OK`, runs the external
command `/bin/rsh -c 'exit 7'` and requires the host client to return 7, then runs a `pwd` PTY row
and asserts a clean close.

The console is never used as an SSH result. A release image without the sshd service row, an
sshd row that never reaches readiness, no SSH banner, host-key/handshake failure,
authentication refusal, a masked remote exit status, PTY failure and session failure each have
their own stage and exit code (see `run.sh --help`).

## Evidence

The runner writes the serial transcript, host-client logs, the per-cell summary and a
`SHA256SUMS` file under `tickets/evidence/artifacts/K700/` in `ravenbsd-prjmgmt`. It resolves
that directory from `RAVEN_EVIDENCE_DIR` or by walking up to the workspace root; it never writes
evidence into the product tree. The summary records the guest CPU count, the elapsed time and the
host load average.

## Mutation

`--password wrong` is the authentication mutation: with sshd present the gate must fail at the
`authentication` stage. On an image without sshd the gate fails earlier at `sshd_missing`; both are
stage assertions, never a pass. Dropping the client exit-code check in `remote_exit_ok` makes
`RemoteExitTest.test_client_that_returns_zero_for_exit_seven_is_a_failure` fail, so a client that
masks the remote status cannot pass.

## Unit checks

```sh
cd tests/gates/ssh-login-0.1.0
timeout 30 python3 -m unittest -v gate_test.py
```

The classifier tests pin that a console transcript, a refused password, a failed handshake, a
failed PTY request and a missing clean close are all failures. The remote-exit tests pin that the
client exit code and the server's reported status must both be 7 for the nonzero row.

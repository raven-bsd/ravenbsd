<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# FreeBSD DTrace port

The add-on uses FreeBSD sources pinned in [`PROVENANCE.toml`](../../PROVENANCE.toml).
The imported sources and their licence notices are in `freebsd/`; the Raven
userland build adapters are in `compat/userland/`. The matching CDDL licence is
`freebsd/cddl/contrib/opensolaris/OPENSOLARIS.LICENSE`.

## ELF and CTF regression

Build the Raven libc sysroot and stage the `zlib` row from `libc/ravenlibc/world.toml`
with `libc-world` for the target architecture. The test expects the resulting
prefix at `build/dtrace-world/<arch>/zlib/dest/usr`; set `DTRACE_WORLD` to use
another staging root. The test builds the original libelf, libctf, and libxo
formatting code against Raven libc and the staged zlib. The guest reads ELF
metadata, checks valid and damaged compressed CTF, and verifies JSON output.

```sh
cargo xtask qtest --case tests/dtrace/cases/dtrace-ctf.toml --arch x86_64
cargo xtask qtest --case tests/dtrace/cases/dtrace-ctf-aarch64.toml --arch aarch64
```

## DTrace command and library objects

`build-dtrace-objects.sh ARCH SYSROOT OUTPUT_DIR` regenerates FreeBSD's D grammar,
scanner, error tags, and DIF subroutine names, then compiles those, the portable
libdtrace code, and the original CLI object against the Raven sysroot. It uses
Berkeley yacc (`YACC` to override) and Flex (`LEX` to override).

`build-cli.sh ARCH SYSROOT ZLIB_PREFIX OUTPUT_DIR` links the original CLI and
libdtrace against Raven libc. For a dynamic image, set `DTRACE_DYNAMIC=1` and
point `DTRACE_LIBC_SO` at the matching Raven libc shared object. The CLI
supports the C engine's built-in probes. Process and runtime-linker debugging,
kernel symbol discovery, and fasttrap are not available yet.

For AArch64 install `rustup target add aarch64-unknown-none` with the
repository's pinned toolchain. The CLI and compiler fixture link that
target's compiler builtins for C `long double` arithmetic. The kernel
and Rust libc continue to use `aarch64-unknown-none-softfloat`.

The native `syscall:raven:<name>:entry` and `:return` probes use the
lowercase names in Raven's `Syscall` table. Calls outside that table appear
as `syscall:raven:raw:entry` and `:return`. Entry exposes the six native
argument words (`arg0` through `arg5`) and the syscall number (`arg6`).
Return exposes the signed native result (`arg0`), positive errno or zero
(`arg1`), and the syscall number (`arg2`). These are scalar ABI words, so
unused entry slots have no defined meaning. Trace-control calls and Linux
personality calls are excluded. Handlers that never return to the dispatcher
emit only entry.

```sh
/bin/dtrace-c -n 'syscall:raven:read:return { trace((int64_t)arg0); }'
```

## Pi 4 installation

Build the kernel objects with `build-kernel-objects.sh`, link them with
`ld.lld -r`, and sign the linked object as `dtrace` with `raven-modsign`.
Use an authorized deployment key and the SHA-256 of the release build ID
(the clean tree's short revision). Set `RAVEN_BOOT_MODULE_POLICY` to the
kernel's policy file: little-endian 32-bit key ID, 32-byte Ed25519 public key,
32-byte SHA-256 digest of the linked object, and the ASCII name `dtrace`.

Add the signed package at `/boot/modules/dtrace.rko` using
`mkinitfs --base` and pass that archive to `cargo xtask image` with
`--platform pi4 --profile pi4-rootfs --initfs <archive>`. Append
`boot-module=dtrace` to the profile's boot command line. Set
`RAVEN_DTRACE_CLI_DIR` to the dynamic CLI output directory to install
`/bin/dtrace-c` and its D bindings and notices on the UFS root.

As root, a minimal live check is:

```sh
/bin/dtrace-c -q -xnolibs -n 'dtrace:::BEGIN { trace((uint64_t)42); exit(0); }'
```

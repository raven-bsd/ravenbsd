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

The kernel tracing engine and complete `libdtrace` and `dtrace` CLI are still
being ported.

<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# RavenBSD Rust toolchain patch set

Status: K02 spike plus the K19 install path, 2026-11-12.

This directory holds the patch series that adds `x86_64-unknown-ravenbsd` (and draft
`aarch64-unknown-ravenbsd` / `riscv64gc-unknown-ravenbsd`) to a released Rust source tree, plus the
bootstrap configuration and the build wrapper for `make toolchain` (ticket K19).

## Status (OBSERVED)

* `git apply --check` of both patches passes against a pristine Rust 1.97.1 tree.
* The real `build.sh` path was exercised manually on the release tarball: extract
  `rustc-1.97.1-src.tar.xz`, apply both patches with `patch -p1`, copy `bootstrap.toml`, then
  `BOOTSTRAP_SKIP_TARGET_SANITY=1 ./x.py check library --target x86_64-unknown-ravenbsd` exits 0.
* `BOOTSTRAP_SKIP_TARGET_SANITY=1 ./x.py build --stage 1 library/std --target
  x86_64-unknown-ravenbsd` exits 0 on the same tree.
* Tarball check wall time: 3:43 (20 logical CPUs, 31 GiB RAM), peak RSS ~1.40 GiB. The
  `library/std` build after the check: 25.7 s, peak RSS ~1.06 GiB. Source tree plus build
  directory on disk: ~7.5 GiB (the tarball itself is 232 MiB).
* A separate clean git-checkout run (`submodules = true`, which fetched a 2.3 GiB
  `src/llvm-project`) took 5:08. The release tarball already contains `library/backtrace` and
  `src/llvm-project`, so this directory's `bootstrap.toml` sets `submodules = false` and relies on
  `llvm.download-ci-llvm = true`.
* The target is registered in `rustc_target` (`Os::Ravenbsd`) and the stage1 compiler built from
  the patched source knows it. The stage0 compiler does not, so bootstrap's target sanity check
  must be skipped; `build.sh` sets `BOOTSTRAP_SKIP_TARGET_SANITY=1` for that reason.
* `python3 toolchain/audit-errno.py` checks the RavenBSD libc errno table against
  `crates/raven-abi/src/errno.rs` and the musl donor oracle; the reviewer's
  `k02-errno-audit.py` also reports no numeric mismatches.
* `bootstrap.toml` with `llvm.download-ci-llvm = true`, `rust.channel = "stable"`, the host and
  `x86_64-unknown-ravenbsd` targets, and `build.extended = true` is accepted by bootstrap.
* K19 ran `make toolchain` end to end on 2026-11-12. The source tarball SHA-256 matched, both
  patches applied, the CI LLVM was downloaded and the stage-1 `x.py install` finished in 6:11 on
  20 logical CPUs. The installed toolchain reports `rustc 1.97.1 (8bab26f4f 2026-07-14) (built
  from a source tarball)` and contains `cargo`, rustc, host std and the
  `x86_64-unknown-ravenbsd` std rlibs. These measurements predate archive-only builds.
* 2026-11-16: the bootstrap target list includes `aarch64-unknown-ravenbsd` and the stage-1
  install now ships `lib/rustlib/aarch64-unknown-ravenbsd` std (`manifest-rust-std-aarch64-
  unknown-ravenbsd`). The compiler-rt C sources are compiled with the host's
  `aarch64-linux-gnu-gcc`; `build.sh` exports `CC_aarch64_unknown_ravenbsd` when that compiler
  is present. Install `gcc-aarch64-linux-gnu` before `make toolchain` on a fresh host.
* Rust's own `src/stage0` pins `1.96.0` as the bootstrap compiler for the 1.97.1 source. That
  download is part of the pinned release, not a substituted version; no nightly is used. The
  `build.sh` check requires the repository's pinned `rustc 1.97.1` to invoke the script.

## Layout

| Path | What |
|---|---|
| `rust-version` | pinned release `1.97.1` and the SHA-256 of `rustc-1.97.1-src.tar.xz` |
| `bootstrap.toml` | stable host compiler, both RavenBSD targets, CI LLVM and distribution settings |
| `patches/0001-add-ravenbsd-targets.patch` | target specs, `Os::Ravenbsd`, supported-target registration, std cfg changes |
| `patches/0002-libc-ravenbsd.patch` | vendored `libc` 0.2.185 with a `ravenbsd` unix module, plus `library/Cargo.toml`/`Cargo.lock` |
| `patches/0003-posix-spawn-ravenbsd.patch` | selects std's `posix_spawn` path for `ravenbsd` and adds the target-libc `posix_spawn*` ABI (K91) |
| `build.sh` | Download, verify, extract, patch, run `x.py dist` and package the component images |
| `audit-errno.py` | repeatable errno audit against `raven-abi` and the musl donor oracle |
| `libc-0.2.185-provenance.md` | exact registry/donor identities, license texts and modified file groups |
| `licenses/` | libc 0.2.185 and Rust 1.97.1 MIT/Apache license texts |
| `ralibc-symbols.txt` | top libc symbols referenced by `library/std` (raw material for K20-K22) |

`build.sh --dry-run` prints the steps without network, extraction or installation.

## K91: std `posix_spawn` (OBSERVED)

`0003-posix-spawn-ravenbsd.patch` applies after 0001/0002 and carries the two changes that make
`std` use `posix_spawn` on `x86_64-unknown-ravenbsd`:

* `library/std/src/sys/process/unix/unix.rs`: `ravenbsd` joins the two `posix_spawn` cfg lists
  and the static-libc `get_posix_spawn_addchdir` branch (weak lookup does not work in a static
  binary).
* `library/libc-ravenbsd/src/unix/ravenbsd/mod.rs`: `use crate::pid_t;`, the 336-byte
  `posix_spawnattr_t`, the 80-byte `posix_spawn_file_actions_t`, the `POSIX_SPAWN_*` constants
  and the `posix_spawn`/`posix_spawnp`/file-action/attr externs, mirroring
  `toolchain/vendor/libc/src/unix/ravenbsd/mod.rs`.

The patch is generated deterministically from a pristine Rust 1.97.1 tree after 0001/0002:
make the two edits, then run `diff -u --label a/<path> --label b/<path>` for each file. The
patch contains no timestamps, host paths or temporary file names. SHA-256:
`c734f6bb2e05ed5137231300c54063979456cf5bed5f0d3f98245bcb47192e13`.

`make toolchain` hashes every file under `toolchain/patches/` into the source stamp, so
adding this patch forces one re-extract and rebuild; later runs with the same series reuse the
stamped tree. `docs/toolchain-posix-spawn.md` records the K91 build and runtime evidence.

## Target properties

* `os = "ravenbsd"`, `family = unix`, `env = relibc`.
* `dynamic_linking = false` (phase 1 is static), `static_position_independent_executables = true`,
  `panic_strategy = Abort`, `has_thread_local = true` (std's thread-local module needs TLS;
  ralibc must provide the block), `linker = "rust-lld"`.
* LLVM target triples are `x86_64-unknown-none`, `aarch64-unknown-none` and
  `riscv64-unknown-none-elf` because LLVM has no RavenBSD OS. This is a pragmatic choice for the
  draft; the object format is ELF in all three cases.

## Redox cfg sites (48 in Rust 1.97.1) and disposition

44 sites are mirrored by adding `target_os = "ravenbsd"` next to `target_os = "redox"`.
Four are deliberately different:

| File:lines | Disposition |
|---|---|
| `library/std/src/fs/tests.rs:1991,2258,2309,2379,2471` | mirrored (test gates) |
| `library/std/src/os/mod.rs:168` | mirrored: `os::redox` extension module is reused for RavenBSD |
| `library/std/src/os/unix/mod.rs:78` | mirrored |
| `library/std/src/os/unix/net/listener.rs:77,95` | mirrored |
| `library/std/src/sys/args/unix.rs:79` | mirrored |
| `library/std/src/sys/env_consts.rs:249` | **not mirrored as-is**: a separate `ravenbsd` module sets `OS = "ravenbsd"` |
| `library/std/src/sys/fd/unix.rs:561,585` | mirrored |
| `library/std/src/sys/fs/unix.rs:31,48,280,413,439,465,857,955,1016,1149,1205,1222,1794,1859,2145,2226,2514,2528` | mirrored |
| `library/std/src/sys/io/error/unix.rs:22` | mirrored |
| `library/std/src/sys/pal/unix/mod.rs:85` | mirrored |
| `library/std/src/sys/pal/unix/sync/condvar.rs:143,198` | mirrored |
| `library/std/src/sys/paths/unix.rs:345` | **not mirrored**: RavenBSD uses the `/proc/self/exe` branch, not `/scheme/sys/exe` |
| `library/std/src/sys/paths/unix.rs:426,440` | mirrored (`home_dir` fallback) |
| `library/std/src/sys/pipe/unix.rs:25` | mirrored |
| `library/std/src/sys/process/unix/unix.rs:299,313` | mirrored (`setgroups` not available yet) |
| `library/std/src/sys/random/mod.rs:61` | **not mirrored**: uses `unix_legacy` (`/dev/urandom`), not `/scheme/rand` |
| `library/std/src/sys/thread/mod.rs:58,84` | mirrored |
| `library/std/src/sys/thread/unix.rs:5` | mirrored |
| `library/std/src/sys/thread_local/mod.rs:64` | mirrored |
| `library/std/tests/thread.rs:83` | mirrored |
| `library/unwind/src/lib.rs:154` | **not mirrored**: `panic=abort`; no `gcc_eh` link |

Additions outside the 48 Redox sites:

* `library/std/build.rs`: mark `ravenbsd` as a platform that does not need
  `restricted_std` (otherwise every std consumer would need an unstable feature).
* `library/std/src/sys/paths/unix.rs`: add `ravenbsd` to the `/proc/self/exe` branch.
* `library/libc-ravenbsd`: libc 0.2.185 with `src/unix/ravenbsd/mod.rs` copied from the
  `redox` module and selected in `src/unix/mod.rs`; its link branch has no native `c`
  dependency. The `FD_CLOEXEC` constant carries a `dead_code` allowance because std does
  not use it yet.
* The errno constants in the copied module are Redox's; a differential audit against Linux's
  values (DR-13) is required.

## Known unknowns

* Only `x86_64-unknown-ravenbsd` was checked end to end. The aarch64/riscv64 target specs are
  draft and untested.
* No executable was linked: `x.py check`/`build library/std` compile the library, but linking
  against ralibc and the userland linker script is K19/K06 work.
* `std::thread`, `std::fs`, `std::process`, `std::net` and TLS will need the ralibc symbols and
  runtime support listed in `ralibc-symbols.txt`; dynamic loading is deferred (`dynamic_linking
  = false`).
* `llvm.download-ci-llvm = true` was accepted by bootstrap but the actual download was not
  exercised; a full toolchain build is required to confirm it.
* The vendored libc is the exact 0.2.185 registry release (archive SHA-256
  `52ff2c0fe9bc6cb6b14a0592c2ff4fa9ceb83eea9db979b0487cd054946a2b8f`, cached
  `.cargo_vcs_info.json` SHA `71d5bfcc1bda05da1783666fc2cd7d9669c9c4c8`), not the different
  `rust-libc` donor checkout at `7631ff2...` (`1.0.0-alpha.5`). Exact identities, license texts
  and modified file groups are recorded in `libc-0.2.185-provenance.md`.

## Build the toolchain archive

`make toolchain` publishes one file:
`target/toolchain-<version>/raven-toolchain-<version>.tgz`.
The archive contains `bin/rustc`, `bin/cargo`, host libraries and the x86_64 and AArch64
RavenBSD standard libraries. It has no enclosing directory. The build leaves `build/toolchain`
and rustup registrations untouched. The lead owns the shared `ravenbsd` link.

The wrapper verifies the pinned Rust source, applies the patch series and runs `x.py dist`
using CI LLVM. Stage 1 is the default; `make toolchain TOOLCHAIN_STAGE=2` selects stage 2.
Source trees and intermediate distribution images stay under `build/`. An existing release
archive is saved under `build/previous-toolchain.*/` before replacement.

Host prerequisites include the pinned stock Rust compiler, Cargo, the targets and LLVM
tools in `rust-toolchain.toml`, `sha256sum tar gzip xz patch python3 cc git readelf`,
curl or wget, and `gcc-aarch64-linux-gnu` for AArch64.

The build runs `libc-pack` and `libc-link` in private per-architecture directories
and verifies their stamps. Each `lib/rustlib/<target>/sysroot/usr` contains C
headers, startup objects, static and dynamic libc, linker scripts and the loader.
The `bin/cargo` launcher selects the bundled rustc and `etc/ravenbsd.toml`, whose
target drivers use the bundled `rust-lld`. Both targets produce dynamic PIEs with
`/usr/libexec/ld-elf.so.1`. Native dependencies may need additional cross compilers
or libraries; this archive does not supply a C++ toolchain.

On an x86_64 GNU/Linux host, extract into a new directory and run from an
application checkout:

```sh
mkdir "$HOME/raven-1.97.1"
tar -xzf /path/to/raven-toolchain-1.97.1.tgz -C "$HOME/raven-1.97.1"
"$HOME/raven-1.97.1/bin/cargo" build --release --target aarch64-unknown-ravenbsd
```

Use `x86_64-unknown-ravenbsd` for x86_64. No rustup registration or OS source tree
is needed. Before publication `toolchain/test-package.sh` extracts the archive
to a different prefix, links an offline Rust application with both targets and
checks the resulting ELF headers, interpreter, libc dependency and permissions.

## Legacy packaging from an existing installation (K548 rev351)

The installed prefix under `build/toolchain` is relocatable (the `rustc`/`cargo` launchers resolve
`$ORIGIN/../lib`), so a `tar.xz` of the prefix is the distributable.

Build the artifact: `make toolchain-dist` (or `sh toolchain/dist.sh --output DIR`). It writes
`ravenbsd-toolchain-<version>-x86_64-unknown-linux-gnu.tar.xz`, `SHA256SUMS`, `install.sh` and
`METADATA` (version, source tarball SHA-256, size, prerequisites and the from-source path).

Install: `sh install.sh --tarball ... --prefix DIR`. It verifies `SHA256SUMS`, extracts the
relocatable prefix and runs `rustup toolchain link ravenbsd DIR`. The default prefix is
`$HOME/.ravenbsd/toolchain`.

Test: `make toolchain-dist-test`. It unlinks the local `build/toolchain`, installs the tarball into a
temporary prefix, builds `toolchain/smoke --target x86_64-unknown-ravenbsd` with only that prefix,
and restores the local link. The local `build/toolchain` must not be needed for the smoke build.

These legacy targets operate separately from `make toolchain`.

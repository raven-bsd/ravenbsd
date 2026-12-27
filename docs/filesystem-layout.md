<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Native image filesystem layout

RavenBSD native images use a usr-only filesystem layout. Legacy top-level
directories are not present and have no compatibility symlinks or runtime path
rewriting. The exact prohibited native paths, including every descendant, are:

- `/bin`
- `/sbin`
- `/usr/sbin`
- `/lib`
- `/libexec`
- `/lib64`
- `/usr/lib64`
- `/usr/local`
- `/addons`
- `/etc/hostid`

`xtask` validates resolved profiles and rootfs trees against this list before an
image is built; a profile or tree containing any prohibited path is rejected.

## Path classification

| Target content | Target path |
|---|---|
| Public and administrative commands | `/usr/bin` |
| Daemons, drivers, and internal helpers | `/usr/libexec` |
| Dynamic ELF interpreter | `/usr/libexec/ld-elf.so.1` |
| Raven Setup modules | `/usr/libexec/raven/modules` |
| Shared libraries | `/usr/lib` |
| Firmware | `/usr/lib/firmware` |
| Static package resources | `/usr/share/<package>` |
| Distribution CA bundle | `/usr/share/ca-certificates/ca-bundle.pem` |
| Administrator trust anchors | `/etc/ssl/certs` |
| Machine-specific private keys | `/etc/ssl/private` |
| Static PID 1 bootstrap | `/init` |

The public administration command is `/usr/bin/raven`: `raven setup` launches
the interactive administration centre and `raven service` manages native
services. Production images do not install the legacy `raven` admin binary
implementation (test-only profiles may retain it for their own fixtures). The
Pi 4 image also carries `rtop` at `/usr/bin/rtop` and the Raven Setup modules
under `/usr/libexec/raven/modules`.

## Runtime defaults

- Native `PATH` default is `/usr/bin`, and `/etc/profile` sets `PATH=/usr/bin`.
- Native shell is `/usr/bin/sh`; account shells default to `/usr/bin/brush`,
  and `/etc/profile` sets `SHELL=/usr/bin/brush`.
- `execvp`-style PATH search is separate from the `ENOEXEC` `execve` fallback,
  which invokes `/usr/bin/sh`.
- `system`/`popen`/`execvP` and the library search order use `/usr/bin/sh` and
  `/usr/lib` respectively (`ld-elf.so.1` default search directory is
  `/usr/lib`).

Host-side source paths and host shebangs remain unchanged; only guest/target
paths in profiles, image trees, service manifests, and target runtime defaults
use this layout. The repository `addons/` directory is only a source and
build-time grouping; installed add-on software and data use the same canonical
native paths as base components, with no `/addons` target prefix.

## System identity files

- `/etc/os-release` is a regular file in the image, never a symlink.
- `/etc/machine-id` is the canonical machine identity. It is generated
  atomically with secure randomness only when absent. An existing identity
  (valid, empty, or malformed) is never regenerated; malformed files are
  reported as errors.
- `/etc/hostid` is not installed. No target consumer requires it; the ZFS
  hostid derivation helper is deferred.

## Testing and image verification

- Test-only executables live in test profiles, not in production images. The
  release pty/console/signal fixtures (`kill-term`, `tmp-writable`, `pty-path`,
  `exec`, `postchild-std`, `openpty-null`) are staged only by the test-only
  `release-test` profile; production `release` images do not carry them.
- `make verify PROFILE=pi4` checks GPT, FAT, the embedded bootstrap and the UFS
  root against the resolved distribution profile and its overlays.
- `cargo test -p xtask` covers the prohibited-path validation and profile
  resolution; `cargo test -p raven-init` covers machine-id handling.

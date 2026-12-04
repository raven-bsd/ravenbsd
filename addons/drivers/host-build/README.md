# Linux KPI host add-on build (P4-HOST-BUILD)

SPDX-License-Identifier: BSD-3-Clause
Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

This add-on packages the P4-KPI Linux KPI host as a reproducible, separate
GPL-2.0 process with a checked licence boundary. It does not change the host,
the driver or the kernel, and it never links the driver into the BSD-3-Clause
base.

## Build

```sh
sh scripts/host-build.sh --out DIR [--rev REV]
```

The wrapper creates a clean `git worktree` of `REV` (default `HEAD`) beside
the clone at `../host-build-worktree`, runs the existing
`addons/drivers/linux-kpi/build.sh` there, and stages the package under
`DIR`. The worktree is removed afterwards. `DIR` is recreated.

Two clean builds of the same revision produce the same `manifest.json`.

## Package layout

```text
manifest.json                  schema, revisions, input and file SHA-256
stage/bin/linux-kpi            GPL-2.0 host executable (separate process)
stage/bin/linux-kpi-host       launcher and usage entry point
stage/licenses/GPL-2.0         GPL-2.0 text from the Linux donor revision
stage/licenses/BSD-3-Clause.txt RavenBSD base licence
stage/NOTICE                   component and licence notice
stage/share/linux-kpi/e1000/   unmodified Linux e1000 driver source
```

`bin/linux-kpi-host --help` prints the add-on usage without a device or QEMU.

## Manifest

`manifest.json` is deterministic JSON: `schema`, `package`, `host_revision`,
the Linux `driver` revision and path, `inputs` (every host, driver and licence
input with kind, path, SHA-256 and revision) and `files` (every staged file
with path, SHA-256 and mode). The host inputs are hashed from the clean
worktree; the driver and licence inputs are hashed from the donor git object at
the recorded revision. There is no timestamp or absolute build path.

## Check

```sh
python3 tests/host-build/check.py --a DIR_A --b DIR_B
python3 tests/host-build/check.py --self-test
```

The check requires identical manifests, re-hashes every staged file and input,
verifies the driver source still matches the donor, runs the usage self-test,
and proves the boundary: the host is a separate `ET_EXEC` executable with no
dynamic dependency and the driver probe inside it, while the tracked base tree
contains no `e1000_*` source, object or symbol. `--self-test` exercises the
hash, extra-file, base-tree and usage checks with fixtures.

## Donor and licence

The driver is `drivers/net/ethernet/intel/e1000` from the read-only Linux donor
recorded in `ravenbsd-resources/donors.lock`, GPL-2.0. The source is copied at
build time and is never committed to the product tree. The host shim follows
the FreeBSD `sys/compat/linuxkpi` BSD-2-Clause reference. Per DR-76 the GPL
driver runs only as this separate add-on process under its own licence.

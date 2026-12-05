<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Release verification tests

`scripts/release-verify.sh` is the independent clean-clone release verifier. This directory holds
its non-build host checks:

```sh
sh tests/release/check-script.sh
```

`check-script.sh` checks the shell syntax, the `--help` path, the `/tmp` scratch-directory guard
and the extra-argument guard. It does not clone, build or run QEMU; the full verification is:

```sh
sh scripts/release-verify.sh /tmp/opencode/release-verify
```

## S865 clean-clone release build

`tests/release/repro/test_repro_release_build.py` exercises
`scripts/repro-release-build.sh` end to end against a small fixture repository:

```sh
timeout 300 python3 -m pytest tests/release/repro -q
```

The fixtures cover a matching clean build, a mismatched image hash, an accepted candidate with a
missing artifact, a stale prebuilt add-on binary, the rebuilt-from-source add-on record and the
prepare/first requirement. The real build is driven by the ticket:

```sh
timeout 300 sh scripts/repro-release-build.sh --prepare
timeout 1800 sh scripts/repro-release-build.sh --build
timeout 300 sh scripts/repro-release-build.sh --compare <accepted-candidate-dir>
```

The checker pins the clone path and `SOURCE_DATE_EPOCH` as recorded build inputs; the brush and
uutils staging builds do not remap their absolute source path, so a clone at a different path
produces different binary bytes even at the same commit.

See `docs/release-verify.md` for the verifier flow and evidence.

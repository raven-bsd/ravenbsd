<!-- SPDX-License-Identifier: BSD-3-Clause -->
# Distribution verification

`make verify PROFILE=pi4` reads the published regular files, checks the manifest
against the selected source and toolchain, and compares the SHA-256 sidecar.
It uses the production GPT scanner, reads the firmware FAT and embedded initfs,
checks the kernel revision, archive CRCs, platform grants, storage service and
root selection, then checks the UFS partition at its actual byte offset. It
compares the profile files, modes, runtime, services, drivers, Setup modules,
CA data and persistent overlays against the resolved profile. The firmware DTB
is pinned independently of the bootstrap's `devd` fallback DTB. On hardware
`devd` first requests the live boot blob.

`make verify PROFILE=rpi4-0.1-release` also checks the mini UART Bluetooth
overlay, hosted BWFM executable and radio service overrides. It reads the
Cypress inventory, licence, provenance and firmware from UFS, checking the
approved hashes, ownership and read-only modes.
The radio profile verifies archive entries against the bootstrap profile
and UFS entries against the complete release and rootfs spec. Executables on
both filesystems undergo the architecture and dynamic-link checks. Shared
build products must match; the recovery account file, getty and mount table
are checked against their respective sources. For this profile the inventory
lists the archive and checks the session and network payload on the image's
UFS partition. A standalone archive inventory can only check the bootstrap.

For a read-only archive listing use `scripts/release-inventory.sh
build/images/ravenbsd-pi4.img`. This also accepts internal UEFI images and
`--initfs FILE --kind uefi` or `--initfs FILE --kind pi4`. It checks launchers
and NIC configuration and prints paths, lengths, modes and CRCs.

## Comparing clean builds

Use two clean checkouts of the same revision with independent build directories,
the same host toolchain, and the same `SOURCE_DATE_EPOCH` (default: commit
timestamp). Run `make image PROFILE=pi4 CLEAN=1 JOBS=4` and
`make verify PROFILE=pi4` in each. Compare the manifests, run `sha256sum` on
each image and use `cmp` on both image paths. A difference requires inspecting
the first differing sector, partition and file before making a reproducibility
claim. Matching results cover that revision and environment only.

For a cold Cargo comparison set `CARGO_HOME` to a new, empty absolute directory
in one checkout. Brush uses the `uucore` formatter with `UUCORE_TARGET_UTIL=brush`
so other utilities unpacked in a warm registry cannot change its embedded text.

The x86_64 emulation workflow uses `cargo xtask image --arch x86_64 --profile
release`. Keep all test modifications on [private copies](ufs-inject.md).

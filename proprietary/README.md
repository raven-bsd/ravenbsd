<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->
# Separately licensed firmware

The [Cypress agreement](firmware/cypress/LICENSE) says that downloading,
installing or using the software constitutes acceptance. It permits binary
redistribution in object code form solely for use with Cypress integrated
circuits, subject to its terms, including applicable export controls.
The firmware remains under those terms. The repository's BSD licence covers
RavenBSD's own code and inventory metadata.

## Raspberry Pi 4 Model B

The [inventory](firmware/cypress/PROVENANCE.toml) maps the installed filenames
to the exact upstream revisions, original paths, Git blob IDs and notices.
The Wi-Fi binary (standard variant), board settings and regulatory data come
from one [Raspberry Pi distribution revision](https://github.com/RPi-Distro/firmware-nonfree/blob/323b1ec66b69c7b8f0f5cfa47e282d085b2e129e/debian/copyright#L597).
The [Bluetooth patch](https://github.com/RPi-Distro/bluez-firmware/blob/924fde7d1f0613d796e4512ac44ac33e4b91c4e3/debian/copyright#L19)
targets BCM4345C0. Both packages supply the same agreement. The local copy
removes Debian copyright-file formatting. The four device files are unchanged.

Only the AArch64 `rpi4-0.1-release` SD image stages this package, under
`/lib/firmware/cypress` on UFS. The build checks the pinned checksum list
and verifies the source and staged files offline. The Ethernet recovery
profile omits radio firmware. Pi boot firmware is a separate build input.
Current physical probes identify the controllers only. Packaging does not
authorize patching, select a country or start radio transmission.

From the repository root, verify the local package with:

```sh
(cd proprietary/firmware/cypress && sha256sum -c SHA256SUMS)
cargo test --locked --offline -p xtask --lib cypress_
cargo test --locked --offline -p raven-pi4 --features bwfm --test bwfm
```

For updates, check each file's redistribution terms, source revision,
hardware match and blob ID. Keep the licence, inventory and `SHA256SUMS`
with the files. `xtask` and the runtime loaders share the checksum list
pin in `crates/raven-pi4/src/firmware.rs`. Review its changes against all
the upstream inputs. Never
substitute a different board's regulatory data. Review redistribution
before publishing a repository, source archive or release containing
these assets. Profile selection does not filter source archives.

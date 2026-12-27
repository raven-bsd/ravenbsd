<!-- SPDX-License-Identifier: BSD-3-Clause -->
# Developer edits to offline UFS images

Work on an unmounted private regular file. `scripts/raven-ufs` rejects symlink
targets and physical devices. `ufs-inject` detects raw UFS, a single UFS GPT
partition, or an ESP followed by UFS. It uses the Rust GPT scanner and bounds
filesystem writes to the selected slice. `--offset` and `--size` are in bytes.

```sh
make ufs-selftest
cp -L build/images/ravenbsd-pi4.img build/trial.img
scripts/raven-ufs check build/trial.img
scripts/raven-ufs ls build/trial.img /etc
scripts/raven-ufs put etc/motd /etc/motd build/trial.img
scripts/raven-ufs mkdir /opt/trial build/trial.img
scripts/raven-ufs sync staging /opt/trial build/trial.img
scripts/raven-ufs --recursive rm /opt/trial build/trial.img
```

`--delete sync` removes entries absent from the source. Save a backup before
editing or attempting `repair`. Writes run a filesystem check. An edited copy
has no valid distribution checksum. Rebuild through [xtask](build-image.md)
to publish updated content.

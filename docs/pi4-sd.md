<!-- SPDX-License-Identifier: BSD-3-Clause -->
# Installing RavenBSD on an SD card

## Flash an existing image

**Back up the SD card. Writing erases the selected card.** Insert it and
close any files open on it. Keep the three
release files together with their original names:

```text
ravenbsd-rpi4-0.1-release.img
ravenbsd-rpi4-0.1-release.img.sha256
ravenbsd-rpi4-0.1-release.manifest.json
```

From the repository root in a Linux terminal, run:

```sh
make flash IMAGE="$HOME/Downloads/ravenbsd-rpi4-0.1-release.img"
```

For an image in `build/images/`, the shortcut is `make flash PROFILE=rpi4-0.1-release`
or `make flash PROFILE=pi4`. Both forms use the existing files, even if the
checkout has moved to another revision. To build a new image first, see
[building a Pi 4 distribution](build-image.md).

1. Run Make as your normal user. It uses `target/release/raven-flash` or an
   installed `raven-flash`. If neither is available, it builds just the utility
   with Cargo and the libblkid development files. Only the flasher uses `sudo`.
2. The flasher verifies the image, checksum and manifest before listing eligible
   cards. Check the model, capacity and device path. Type the exact whole-device
   path shown for your card **once**. Press Enter on an empty line to cancel.
3. After confirmation, the flasher automatically unmounts the selected card's
   direct desktop mounts under `/media/` or `/run/media/`. Listing cards and
   cancelling leave mounts untouched.
4. Wait for the message confirming that all writes were flushed and every byte
   was verified. Then remove the card safely and insert it into the Pi.

If your card is missing from the list, repeat the command with `VERBOSE=1`
to see exclusion reasons. If a partition is busy, close applications and
terminals using it and retry. There is no force option.

## Standalone Linux utility

Build `cargo build --locked --release -p raven-flash` on a Linux host with
libblkid development files. Distribute `target/release/raven-flash` separately
from the three image files. Use a compatible 64-bit Linux system with libblkid,
procfs, sysfs, udev and disk sequence ioctls (Linux 5.16 or later). Allow RAM
for an immutable copy of the complete image. The binary needs no checkout,
Cargo, Python or xtask at runtime.

For downloaded images, obtain the checksum through a trusted channel and
compare it with the digest shown by `make flash IMAGE=… VERBOSE=1` before
confirming. The sidecars check consistency; neither authenticates the distributor.
With a standalone executable and no checkout, run:

```sh
./raven-flash verify ravenbsd-rpi4-0.1-release.img
sudo ./raven-flash ravenbsd-rpi4-0.1-release.img
```

The utility requires a positively identified writable removable SD card with
512-byte logical sectors. Existing boot partitions are normal. System mounts,
swap, layered storage, ambiguous mounts and unidentified devices are refused.

The writer rechecks the selected disk under exclusive access, checks sequence
and size during transfer, flushes and invalidates the block cache, and compares
every image byte on read-back. If it reports an error or is interrupted, treat
the card as incomplete. Wait for successful verification before removal.
The image contains a firmware FAT32 partition and a writable UFS2 root.
On larger cards the unused tail stays untouched. Leave the secondary GPT at
the end of the image. Continue with [board evidence](pi4-bringup.md).

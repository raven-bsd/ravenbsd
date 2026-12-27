<!-- SPDX-License-Identifier: BSD-3-Clause -->
# Installing RavenBSD on an SD card

[Build and verify](build-image.md) the Pi 4 distribution first. The image is a
raw 512-byte-sector disk. Partition 1 is the firmware FAT32 filesystem, and
partition 2 is the writable UFS2 root. The firmware loads `kernel8.img`, which
contains the kernel and the v2 bootstrap archive. The storage stack pivots to
partition 2. The secondary GPT remains at the last sector of the **image**.
Writing to a larger card leaves the unused tail untouched. Resizing, relocating
GPT and post-processing are unnecessary. A conventional raw image writer can
copy this file starting at byte zero.

## Standalone Linux utility

Build `cargo build --locked --release -p raven-flash` on a Linux host with
libblkid development files. Distribute `target/release/raven-flash` separately
from the three image files. Use a compatible 64-bit Linux system with libblkid,
procfs, sysfs, udev and disk sequence ioctls (Linux 5.16 or later). Allow RAM
for an immutable copy of the complete image. The binary needs no checkout,
Cargo, Python or xtask at runtime.

Obtain the checksum through a trusted channel and compare it with the displayed
digest. A sidecar and manifest supplied together check consistency; neither
authenticates the distributor. Keep the original three filenames together.
Use a foreground controlling terminal and privileges sufficient for exclusive
block access and cache invalidation. Run these commands individually. For the
radio release use `ravenbsd-rpi4-0.1-release.img` in both image commands:

```sh
raven-flash verify ravenbsd-pi4.img
raven-flash list
raven-flash ravenbsd-pi4.img
```

**Writing destroys data.** Back up the card. Check the physical reader, device
path, manufacturer, model, serial, size, partition boundaries and signatures.
The USB serial identifies the reader. Choose the numbered card explicitly,
then type the exact `ERASE` line displayed by the program. Cancel with Ctrl-C
before confirmation if anything is uncertain. There is no default or force mode.

The utility requires positive SD identification, a writable removable whole
disk and 512-byte logical sectors. It supports native SD with a CID and a
small set of SD readers (`05e3:0727`, `05ac:8403`, `0bda:0129`) with matching
udev classification and serial. Unsupported readers, unresolved host storage,
mounts, swap, holders, duplicate serials, layered devices, flagged partitions,
unknown partition types, EFI partitions and
protected signatures cause refusal. This can exclude previously imaged cards
with an ESP, including a previous RavenBSD image. No mappings or mounts are
changed. Do not override a refusal.

The writer rechecks the selected disk under exclusive access, checks sequence
and size during transfer, flushes and invalidates the block cache, and compares
every image byte on read-back. If it reports an error or is interrupted, treat
the card as incomplete. Wait for successful verification before removal.
Continue with [board evidence](pi4-bringup.md).

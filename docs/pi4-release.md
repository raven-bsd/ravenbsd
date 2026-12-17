<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Pi 4 release image and serial gate (REL3)

Status: host image and transcript checker OBSERVED. No Pi 4 board transcript exists; every board
gate below is UNVERIFIED. The REL3d refresh rebuilt and checked the image on master `d97f7c1a`
(section 2.2). The release session uses `/bin/rsh`; `/bin/login` and getty provide the login
prompt. brush is staged but cannot spawn a session yet.

## Pi rootfs interactive parity

The installable `pi4-rootfs` image now carries the same interactive userland and login session
as the QEMU `0.1.0-ufs` image, while retaining Pi hardware drivers and services. The profile
comparison test requires every QEMU UFS staged path except the hardware-specific `virtio-net`
provider to exist in `pi4-rootfs`.

* `/etc/profile` is the UFS colour profile (`TERM=xterm-256color` unless `dumb`), and the rootfs
  stages `/etc/brush/brushrc`, `/etc/brush/bobtheshell.sh` and `/etc/brush-compat.sh`.
  `bobtheshell` shows coloured path/status segments, history, aliases, `LS_COLORS` and `$`/`#`
  from the effective UID: `raven` gets `raven$ `, while `root` gets `raven# `.
* The shared account files give both `root` and `raven` the `/bin/brush` login shell.
* The QEMU UFS userland fragments are referenced directly where hardware-neutral: dtrace,
  SSH/SCP/SFTP and TLS libraries, openrsync, disk tools (`lsblk`, `newfs`, `gpart`), grep, full
  uutils slice, pagers/editors/man pages/locales, doas/su/logger/syslogd, pfctl, curl/wget with
  CA certificates, `raven` administration, and shutdown/reboot/poweroff.
* The Pi runtime policy is persistent rather than the QEMU one-shot test policy: `getty`
  restarts after shell exit, resident services retain normal restart rules, and the Pi profile
  does not stage `exit_when_exits`. `getty` still waits for the bounded pre-login USB readiness
  helper, keeps `net`/`resolv` late-bound, and grants them to the login shell.
* `/etc/raven/boot-quiet` is staged for the concise styled boot report.
* UFS root metadata matches the QEMU payload: `/home/raven` is owned by `1000:1000`,
  `/tmp` is `1777`, `/var/log` and TLS certificate directories exist, and `/bin/sh` is
  staged from brush. Both the bootstrap and post-pivot mount tables mount the dedicated
  1777 `tmpfs:` service at `/tmp` (with `ramfsd` ordered after `tmpfs`), so brush command
  substitution and history can write there as `raven`. Getty launches each login shell with
  that account's home directory as both cwd and `PWD`: root starts in `/root`, `raven` starts
  in `/home/raven`, and other accounts use their passwd home.
* The appended Pi initfs limit is 128 MiB, shared by the pre-MMU probe, post-MMU validator and
  image builder. The parity initfs is roughly 66 MiB; the build refuses larger payloads instead
  of producing an image whose initfs early boot would ignore.

Host tests verify the profile path parity, getty policy, and persistent console policy. The
aarch64 dtrace syscall-ring qtest passes; a manual aarch64 QEMU boot of the UFS image shows the
coloured `raven#` prompt and working commands. The QEMU `usb-keyboard*` and `usb-startup-*`
regressions remain green.

## 1. Profile

`profiles/pi4-release.toml` extends `base` (the loader permits one level and `pi4` already extends
`base`) and carries the Pi 4 boot cmdline and EMMC2/blockd staging entries. The release fragments
add:

* shell services and first-party tools;
* the aarch64 brush and uutils `ls` slice;
* `/etc/passwd`, `group`, `shadow`, `profile`, `motd`, `/bin/getty` and `/bin/login`;
* netd in DHCP-first mode (`netd nic dhcp-first`, `needs = scheme:nic`);
* pcid, devd (`dtb launch`, enabled, `platform-root`), the disabled platd/genet service entries,
  and the release `drivers.conf` with the GENET `slots=platform` entry plus the P12 platd
  multi-window plan (`mailbox=3:64 gpio=4:180 rng=5:40 dma=6:256`);
* `/etc/pi4.dtb` from the P8 host fixture (`tests/fixtures/pi4-release/build.sh`); the live
  firmware DTB remains a board follow-up.

Build:

```sh
RAVEN_RPI_FIRMWARE=/path/to/rpi-firmware/boot \
    cargo xtask image --arch aarch64 --platform pi4 --profile pi4-release
```

## 2. Host check

```sh
scripts/pi4-release.sh --check
```

It runs `scripts/pi4-serial.sh --check` (firmware/DTB/FAT), verifies the `kernel8.img` banner and
checks the release initfs paths: `/sbin/{vfsd,netd,platd,genet,pcid,devd}`,
`/bin/{rsh,login,getty,brush,ls,ping}`, the account files, `/etc/drivers.toml` and `/etc/pi4.dtb`.
The DTB check compares the FDT magic/totalsize/CRC-32 of the staged blob with the validated
fixture. The manifest linter fails if devd/netd are disabled, devd is not `dtb launch`, the
devd `platform-root` grant or `scheme:plat`/`scheme:dev`/`scheme:nic` provides are missing, the
genet/platd svcd entries are enabled (duplicate launchers), netd is not DHCP-first behind
`scheme:nic`, the drivers table lacks the GENET `slots=platform` or P12 platd multi-window entry,
or a duplicate genet/platd launcher is present. It never opens a serial port and never claims a
board result.

## 2.1 Reproducibility

```sh
scripts/pi4-release.sh --repro
```

The repro check removes `build/fixtures`, rebuilds the Pi 4 DTB fixture, builds the release image
twice, compares both SHA-256 values and runs the full `--check` on both. It writes only under
`build/`. A mismatch or a failed check exits nonzero and prints the logs.

## 2.2 Release refresh (REL3d, 2026-11-18)

On master `d97f7c1a` the host path was rebuilt and checked end to end against the current
aarch64 dynamic userland:

* `cargo xtask image --arch aarch64 --platform pi4 --profile pi4-release` — exit 0;
  `build/aarch64/ravenbsd-pi4.img` is 335544320 bytes, SHA-256
  `0a3e917d45e80d38c2c2e842639bca77a38a6457c86bfd4b03a254d7cf8c64d4`.
* `scripts/pi4-release.sh --check` — exit 0, `pi4-manifest: PASSED`; every release initfs
  path is present and `/etc/pi4.dtb` matches the validated FDT (totalsize 371, CRC-32
  `4047538b`).
* The staged dynamic `/bin` has 10 aarch64 `ET_DYN` binaries with `DT_NEEDED libc.so.1` and
  no `DT_TEXTREL`/`DF_TEXTREL` entry; `/bin/rsh` is PIE (`FLAGS_1: PIE`).
* `cargo xtask qtest --case dynamic-userland --arch aarch64` — exit 0 on QEMU virt.

This is not a board result and not a literal `raspi4b` disk boot: this host's QEMU has no
`raspi4b` machine and the USB-TTL adapter is still missing. Board serial, the GENET
link/DHCP lease and the gateway ping remain UNVERIFIED.

## 3. Flash and capture

```sh
# owner only; writes the image to the SD card block device
scripts/pi4-release.sh --flash /dev/sdX --device /dev/ttyUSB0

# or capture an already-flashed image
scripts/pi4-release.sh --device /dev/ttyUSB0

# check an existing transcript
scripts/pi4-release.sh --log /path/to/serial.log
```

Capture uses `scripts/pi4-serial.sh` conventions: 115200 8N1, `console=ttyAMA0`, timestamped log,
image SHA-256 header. The checker requires the boot/kernel banner, login prompt, password prompt,
`raven#`, `ls /bin` with `rsh` and `brush` visible, a ping reply (`bytes from`), and `init exited
(0)`. It fails on panic/EXCEPTION, failed login or ping timeout. Markers live in
`tests/fixtures/pi4-release/gate-markers.txt`; no fixture substitutes for a board log.

## 4. Platform and network dependencies

P8 `devd dtb launch` is enabled with the `platform-root` grant (P10 merged). P8b's multi-window
launcher is merged, so the release `drivers.conf` now carries the P12 platd entry with three MMIO
windows and one DMA buffer:

```
bar=0 bar=1 bar=2 resources=dma dma_size=256
mailbox=3:64 gpio=4:180 rng=5:40 dma=6:256
```

`devd` creates windows 3/4/5 in declaration order and DMA slot 6. The platd and genet svcd service
entries stay disabled so `devd` is the only launcher. netd waits for `scheme:nic` and uses
DHCP-first addressing (REL4b).

The host fixture DTB is the P8b platd tree with the three-window node; it is staged as
`/etc/pi4.dtb`. The live firmware DTB, the real window mapping, the GENET link/DHCP lease and the
gateway ping remain UNVERIFIED without the owner's serial log. A missing board transcript is not a
pass, and the platd/genet service entries are not duplicated by svcd.

## 5. Board checklist (UNVERIFIED)

1. Build the image, record its SHA-256 and run `scripts/pi4-release.sh --check`.
2. Flash the SD card and capture the PL011 UART at 115200 8N1.
3. Log in as `root`/`raven`; confirm `raven#`, `ls /bin` and `ping <gateway>`.
4. Run `scripts/pi4-release.sh --log <serial.log>`; attach the PASS/FAIL output, commit and log
   SHA-256.
5. If the boot stops, attach the first failing line; do not claim later gates.

The GENET board values and the netd DHCP/ping transcript remain UNVERIFIED until P8 and a real
board log exist.

## 6. Provenance

No donor code was read or copied for REL3; the profile, scripts, fixtures and this document are
first-party BSD-3-Clause work.

<!-- SPDX-License-Identifier: BSD-3-Clause -->
# Pi 4 board evidence

Use the [verified distribution](pi4-sd.md). Record the manifest, commit, image
SHA-256, card identity, reader, board revision, power supply and test date.
With power disconnected, wire a 3.3 V TTL UART: Pi pin 6 to ground, pin 8 TX
to adapter RX, pin 10 RX to adapter TX. Leave adapter VCC disconnected.
Use 115200 8N1 with flow control disabled. Attach HDMI and a USB keyboard for
the [UI test](pi4-ui-evidence.md). Use a 5 V/3 A supply.

```sh
scripts/pi4-serial.sh --check
scripts/pi4-serial.sh --markers
scripts/pi4-serial.sh -d /dev/ttyUSB0 -l build/pi4/boot.log
```

For `rpi4-0.1-release`, pass `-i build/images/ravenbsd-rpi4-0.1-release.img`
to both `--check` and the capture command. The serial helper verifies the
selected distribution before opening the UART.

Select the actual UART adapter. Start logging before applying power. Preserve
the first failure and the complete transcript. Capture the firmware and kernel
banner, hardware identification, EMMC2, block and UFS startup, login prompt,
`/usr/bin/uname -a`, `ls /usr/bin`, the `NEEDED libc.so.1` record, the root
mount, network readiness, DHCP, ping and clean shutdown.
Write a unique test file on the persistent root, sync, reboot, and record its
contents after the second login. Stop capture with Ctrl-C.

```sh
scripts/pi4-serial.sh --grade -l build/pi4/boot.log
sh scripts/pi4-genet-evidence.sh build/pi4/boot.log
sh scripts/pi4-soak.sh build/pi4/boot.log
```

Use separate logs for deliberate login failures and release grading. A host
check or a QEMU run cannot establish physical EMMC2, GENET, UART, HDMI, USB or
persistence results. Keep board claims tied to the original capture.

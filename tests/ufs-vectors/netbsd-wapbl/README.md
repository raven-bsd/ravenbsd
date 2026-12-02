<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->
# NetBSD-created WAPBL golden images

These are genuine NetBSD 10.2 journaled UFS2/WAPBL images, created on a real NetBSD 10.2
amd64 guest under QEMU/KVM. They are generated test data, not copied source; the images are
provenance-ignored and the NetBSD source remains read-only donor material.

## Origin

| Item | Value |
|---|---|
| Release | NetBSD 10.2 (GENERIC, built 2026-09-15) |
| ISO | https://cdn.netbsd.org/pub/NetBSD/images/10.2/NetBSD-10.2-amd64.iso |
| ISO bytes | 654661632 |
| ISO MD5 (published) | `af26a00ac59b91f0074190817442ef9b` |
| ISO SHA-512 | `852a43c498e539fa825775bb32d819cc61d5efa1e644f574147b5804d587ca1376512b74446fd4a9f47b304987211b3b0794d184e048c19b347e69b2676abfb7` |
| Guest | NetBSD 10.2 amd64, single-user installer ramdisk |
| ISO modification | `boot.cfg` adds `consdev=com0,115200`, selects single-user, timeout 2 |

QEMU: `qemu-system-x86_64 -enable-kvm -cpu host -m 1024 -display none -serial stdio
-monitor none -no-reboot -cdrom <serial.iso> -boot d -drive file=<disk>,format=raw,if=ide`.

## Images

| File | State | Raw SHA-256 | gzip SHA-256 |
|---|---|---|---|
| `clean.img.gz` | clean, unmounted after `sync` | `64f933a267594a3255249fcd4035dfe2a49087ebce0a5c7dd070c4064835ecc0` | `adb6f08617fa0dad59382d8c02176d41ed30c03a5ef482b21d759dc125d81e00` |
| `dirty.img.gz` | real interrupted NetBSD WAPBL transaction (QEMU SIGKILL, no sync/umount) | `03453598cacb2709c9159713650a250af54616d55790da69ea3c946f31e13606` | `64fe9fc7923efc36e68569a6dc08a2503d9fa0387a66e169776f96a559994909` |

Both are 32 MiB raw disks; partition `a` starts at offset 0 with the FFS superblock at 8192.

## Guest creation commands

```text
mount -t tmpfs tmpfs /tmp
newfs -O 2 -b 4096 -f 512 /dev/rwd0a
mount -o log /dev/wd0a /mnt
mkdir /mnt/dir /mnt/emptydir
printf 'hello from NetBSD\n' > /mnt/file1 ; chmod 640 /mnt/file1
printf 'second file in dir\n' > /mnt/dir/file2 ; chmod 600 /mnt/dir/file2
dd if=/dev/zero of=/mnt/big bs=4096 count=3 ; chmod 644 /mnt/big
ln /mnt/file1 /mnt/hard
ln -s file1 /mnt/link
mkfifo /mnt/fifo
sync
umount /mnt
fsck_ffs -n /dev/rwd0a
dumpfs /dev/rwd0a
```

The dirty image was made from a copy of the clean image with `mount -o log /dev/wd0a /mnt`,
`dd if=/dev/zero of=/mnt/dirty bs=65536 count=16`, `mkdir /mnt/dirtydir`, a note write, and an
abrupt QEMU SIGKILL after one second; no `sync` and no `umount`. NetBSD `fsck_ffs -n` on it
reports `File system is journaled; replaying journal` and `CANNOT REPLAY JOURNAL IN -n MODE`.

A copy mounted with `mount -o log` replays the journal in the NetBSD kernel; the committed
state is the clean tree (the interrupted file/directory transactions rolled back), which is
`replay.manifest.txt`.

## Manifest

`manifest.txt` and `replay.manifest.txt` use the nine-field B63 format:
`path|type|mode|uid|gid|size|sha256|link-target|nlink`, generated inside the guest with
`find`, `stat -f` and `sha256 -q`.

## Evidence

`creation-clean.log` is the full serial creation log (newfs, mount -o log, file writes,
manifest, `fsck_ffs -n` exit 0, `dumpfs`). `creation-dirty.log` is the interrupted run;
`dirty-check.log` is the NetBSD `fsck_ffs -n` on the dirty image; `dirty-replay.log` is the
kernel replay, post-replay manifest, `fsck_ffs -n` and `dumpfs`. `dumpfs-clean.txt` is the
clean superblock record.

The Raven-written journaled image check is
`sh tools/ufs-oracle/netbsd-wapbl/check-interop.sh --image build/p5f-raven.img`; it runs the
real NetBSD `fsck_ffs -n` and `dumpfs` in the same guest.

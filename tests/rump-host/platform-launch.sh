#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"
out=build/fixtures/rump-platform-launch
mkdir -p "$out"

# Reuse the production svcd/devd/platd fixture and its independent platform client.
sh tests/fixtures/pi4-platd/build.sh
package=build/rump-host
if [ ! -f "$package/include/raven_host_numbers.h" ]; then
    sh addons/drivers/rump/build.sh
fi
sysroot=$root/$package/sysroot
flags="--target=x86_64-unknown-none-elf --sysroot=$sysroot -ffreestanding -fno-stack-protector -fno-pie -I$package/include"
clang $flags -c tests/rump-host/platform-launch.c -o "$out/client.o"
clang $flags -c addons/drivers/rump/src/platform.c -o "$out/platform.o"
lld=$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld/ld.lld
"$lld" -static -Ttests/libc/target/x86_64.ld -z max-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
    "$out/client.o" "$out/platform.o" -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
    "$sysroot/usr/lib/crtn.o" -o "$out/client"

python3 - "$out" <<'PY'
from pathlib import Path
import os
import runpy
import sys

out = Path(sys.argv[1])
fixture = Path("tests/fixtures/pi4-platd")
dtb = runpy.run_path(str(fixture / "generate.py"))
tree = dtb["tree"]()
tree.children.insert(0, dtb["Node"]("mac-client@fd590000", [
    ("compatible", dtb["text"]("raven,mac-client")),
    ("reg", dtb["be32"]([0, 0xfd590000, 0, 0x1000])),
]))
(out / "devices.dtb").write_bytes(dtb["encode_tree"](tree))
(out / "drivers.toml").write_text(
    '[[driver]]\nname = "mac-client"\ncompatible = "raven,mac-client"\n'
    'exec = "/bin/mac-client"\nargs = ["bar=0"]\n\n'
    + (fixture / "etc/drivers.toml").read_text())

# Use the shipped devd manifest's grants, namespace and launch policy.
# This small fixture has no logd/initfsd daemons; devd reads the kernel initfs.
# Add a readiness marker so svcd cannot finish before the early client succeeds.
source = Path(os.environ.get("RAVEN_DEVD_MANIFEST",
                            "profiles/pi4-rootfs.d/devd.manifest")).read_text()
assert 'provides = ["scheme:plat"]' in source.splitlines()
lines = []
for line in source.splitlines():
    if line.startswith("needs ="):
        line = "needs = []"
    elif line.startswith("provides ="):
        line = 'provides = ["scheme:macproof", "scheme:plat"]'
    lines.append(line)
(out / "devd.toml").write_text("\n".join(lines) + "\n")
PY

target_dir=${CARGO_TARGET_DIR:-target}
target=x86_64-unknown-none
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$target_dir/$target/release/raven-init:0755" \
    "/sbin/devd=$target_dir/$target/release/raven-devd:0755" \
    "/sbin/platd=$target_dir/$target/release/raven-platd:0755" \
    "/bin/mac-client=$out/client:0755" \
    "/bin/plat-client=$target_dir/$target/release/pi4-platd-client:0755" \
    "/etc/pi4.dtb=$out/devices.dtb:0644" \
    "/etc/drivers.toml=$out/drivers.toml:0644" \
    "/etc/services.d/devd.toml=$out/devd.toml:0644" \
    "/etc/services.d/plat-client.toml=tests/fixtures/pi4-platd/etc/plat-client.toml:0644" \
    "/etc/svcd.conf=tests/fixtures/pi4-platd/etc/svcd.conf:0644"

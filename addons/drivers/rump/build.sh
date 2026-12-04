#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the rump driver host as a separate add-on process.
#
# The host links the unmodified NetBSD lib/librumpuser sources (BSD-2-Clause)
# against the Raven host shim (BSD-3-Clause) and the Raven libc.  The NetBSD
# donor is read-only; its sources are copied at build time, hashed and recorded
# in the package manifest, and never committed to the product tree.  The stub
# PCI driver is compiled against the host's NetBSD-shaped kernel API.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
if [ "$arch" != x86_64 ]; then
    echo "rump-host: x86_64 only" >&2
    exit 77
fi

donor=
for candidate in \
    "$root/../../../ravenbsd-resources/netbsd" \
    "$root/../../ravenbsd-resources/netbsd" \
    "$root/../ravenbsd-resources/netbsd"; do
    if [ -d "$candidate/lib/librumpuser" ] && [ -d "$candidate/sys/rump" ]; then
        donor=$candidate
        break
    fi
done
if [ -z "$donor" ]; then
    echo "rump-host: ravenbsd-resources/netbsd not found" >&2
    exit 2
fi

for tool in clang llvm-ar python3; do
    command -v "$tool" >/dev/null 2>&1 || {
        echo "rump-host: $tool is required" >&2
        exit 2
    }
done
if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' || true)
    directory=$(rustc --print sysroot 2>/dev/null)/lib/rustlib/$host/bin/gcc-ld
    [ -x "$directory/ld.lld" ] || {
        echo "rump-host: ld.lld is required" >&2
        exit 2
    }
    PATH="$directory:$PATH"
    export PATH
fi

out=$root/build/rump-host
sysroot=$out/sysroot
inc=$out/include
src=$out/src
obj=$out/obj
bin=$out/bin/rump-host

echo "rump-host: refreshing libc"
if [ -s "$root/build/x86_64/libc.a" ] && [ -s "$root/build/x86_64/crt1.o" ]; then
    echo "rump-host: reusing $root/build/x86_64/libc.a"
else
    cargo xtask libc-pack --arch x86_64 --out "$root/build/x86_64" >/dev/null
fi

rm -rf "$out"
mkdir -p "$sysroot/usr/include" "$sysroot/usr/lib" "$inc" "$src/rumpuser" \
    "$obj" "$out/bin" "$out/licenses"

cp -a libc/ravenlibc/include/. "$sysroot/usr/include/"
cp -a libc/ravenlibc/arch/x86_64/include/. "$sysroot/usr/include/"
cp -a libc/ravenlibc/abi/generated/include/. "$sysroot/usr/include/"
cp "$root/build/x86_64/libc.a" "$root/build/x86_64/crt1.o" \
    "$root/build/x86_64/crti.o" "$root/build/x86_64/crtn.o" "$sysroot/usr/lib/"
cp "$(clang --print-resource-dir)/lib/linux/libclang_rt.builtins-x86_64.a" \
    "$sysroot/usr/lib/libclang_rt.builtins.a"

# The NetBSD runtime, taken as-is with its notices.
for file in rumpuser.c rumpuser_mem.c rumpuser_file.c rumpuser_random.c \
    rumpuser_pth.c rumpuser_errtrans.c rumpuser_sigtrans.c \
    rumpuser_int.h rumpuser_port.h; do
    cp "$donor/lib/librumpuser/$file" "$src/rumpuser/$file"
done
cp "$donor/sys/rump/include/rump/rumpuser.h" "$inc/rumpuser.h.tmp"
mkdir -p "$inc/rump"
mv "$inc/rumpuser.h.tmp" "$inc/rump/rumpuser.h"

# The host shim headers and the unmodified PCI register header.
cp -a addons/drivers/rump/include/. "$inc/"
mkdir -p "$inc/dev/pci"
cp "$donor/sys/dev/pci/pcireg.h" "$inc/dev/pci/pcireg.h"

cp "$root/LICENSE" "$out/licenses/BSD-3-Clause.txt"
cp addons/drivers/rump/licenses/BSD-2-Clause.txt \
    "$out/licenses/BSD-2-Clause.txt"
cp addons/drivers/rump/NOTICE "$out/NOTICE"

target=x86_64-unknown-ravenbsd
common="--target=$target --sysroot=$sysroot -std=gnu11 -O2 -g \
    -fno-stack-protector -fno-pic -fno-pie -ffunction-sections \
    -fdata-sections -Wno-macro-redefined -I$inc -I$src/rumpuser"
rumpcflags="$common -DLIBRUMPUSER=1 -DRUMPUSER_CONFIG=1 -include stdbool.h"
kerncflags="$common -D_KERNEL=1 -include rump_kpi.h"
ldflags="--target=$target --sysroot=$sysroot -fuse-ld=lld -nostdlib \
    -nostartfiles -static -T$root/tests/libc/target/x86_64.ld \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    -Wl,--gc-sections $sysroot/usr/lib/crt1.o $sysroot/usr/lib/crti.o"

echo "rump-host: compile NetBSD lib/librumpuser"
for file in rumpuser rumpuser_mem rumpuser_file rumpuser_random \
    rumpuser_pth rumpuser_errtrans rumpuser_sigtrans; do
    clang $rumpcflags -c "$src/rumpuser/$file.c" -o "$obj/$file.o"
done

echo "rump-host: compile host shim and stub driver"
for file in kpi ioconf mainbus pci host; do
    clang $kerncflags -c "addons/drivers/rump/src/$file.c" -o "$obj/$file.o"
done
clang $kerncflags -c addons/drivers/rump/drivers/stub_pci.c \
    -o "$obj/stub_pci.o"

echo "rump-host: link"
clang $ldflags "$obj"/*.o -L"$sysroot/usr/lib" -lc \
    -lclang_rt.builtins "$sysroot/usr/lib/crtn.o" -o "$bin"

echo "rump-host: donor revision $(git -C "$(readlink -f "$donor")" rev-parse HEAD 2>/dev/null || true)"
sha256sum "$bin"

RUMP_HOST_ROOT=$root RUMP_HOST_OUT=$out RUMP_HOST_DONOR=$donor \
    python3 - <<'PY'
import hashlib
import json
import os
import stat
import subprocess

root = os.environ["RUMP_HOST_ROOT"]
out = os.environ["RUMP_HOST_OUT"]
donor = os.environ["RUMP_HOST_DONOR"]
revision = subprocess.check_output(
    ["git", "-C", os.path.realpath(donor), "rev-parse", "HEAD"], text=True
).strip()
host_revision = subprocess.check_output(
    ["git", "-C", root, "rev-parse", "HEAD"], text=True
).strip()


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def rel(path):
    return os.path.relpath(path, root)


inputs = []
for name in (
    "addons/drivers/rump/include/rump_kpi.h",
    "addons/drivers/rump/include/rumpuser_config.h",
    "addons/drivers/rump/include/sys/device.h",
    "addons/drivers/rump/include/sys/bus.h",
    "addons/drivers/rump/include/sys/systm.h",
    "addons/drivers/rump/include/sys/malloc.h",
    "addons/drivers/rump/include/sys/kernel.h",
    "addons/drivers/rump/include/sys/mutex.h",
    "addons/drivers/rump/include/sys/condvar.h",
    "addons/drivers/rump/include/machine/bus.h",
    "addons/drivers/rump/include/dev/pci/pcivar.h",
    "addons/drivers/rump/src/kpi.c",
    "addons/drivers/rump/src/ioconf.c",
    "addons/drivers/rump/src/mainbus.c",
    "addons/drivers/rump/src/pci.c",
    "addons/drivers/rump/src/host.c",
    "addons/drivers/rump/drivers/stub_pci.c",
    "addons/drivers/rump/licenses/BSD-2-Clause.txt",
    "addons/drivers/rump/NOTICE",
):
    inputs.append({
        "kind": "host",
        "source": "host",
        "path": name,
        "sha256": sha256(os.path.join(root, name)),
        "revision": host_revision,
    })
for name in (
    "rumpuser.c", "rumpuser_mem.c", "rumpuser_file.c", "rumpuser_random.c",
    "rumpuser_pth.c", "rumpuser_errtrans.c",
    "rumpuser_sigtrans.c", "rumpuser_int.h", "rumpuser_port.h",
):
    inputs.append({
        "kind": "donor",
        "source": "donor",
        "path": "lib/librumpuser/" + name,
        "sha256": sha256(os.path.join(donor, "lib/librumpuser", name)),
        "revision": revision,
    })
inputs.append({
    "kind": "donor",
    "source": "donor",
    "path": "sys/rump/include/rump/rumpuser.h",
    "sha256": sha256(os.path.join(donor, "sys/rump/include/rump/rumpuser.h")),
    "revision": revision,
})
inputs.append({
    "kind": "donor",
    "source": "donor",
    "path": "sys/dev/pci/pcireg.h",
    "sha256": sha256(os.path.join(donor, "sys/dev/pci/pcireg.h")),
    "revision": revision,
})
inputs.sort(key=lambda item: (item["kind"], item["path"]))

files = []
for name in ("bin/rump-host", "NOTICE", "licenses/BSD-2-Clause.txt",
             "licenses/BSD-3-Clause.txt"):
    path = os.path.join(out, name)
    mode = stat.S_IMODE(os.stat(path).st_mode)
    files.append({"path": name, "mode": "%04o" % mode, "sha256": sha256(path)})
files.sort(key=lambda item: item["path"])

manifest = {
    "schema": "ravenbsd-host-build/1",
    "package": "rump-host",
    "host_revision": host_revision,
    "donor": {"project": "netbsd", "revision": revision,
              "path": rel(donor)},
    "inputs": inputs,
    "files": files,
}
with open(os.path.join(out, "manifest.json"), "w", encoding="utf-8") as handle:
    json.dump(manifest, handle, indent=2, sort_keys=True)
    handle.write("\n")
print("rump-host: manifest %s/manifest.json" % (out,))
PY

echo "rump-host: built $bin"

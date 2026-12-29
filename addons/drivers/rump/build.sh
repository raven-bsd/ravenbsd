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
driver=${RAVEN_RUMP_DRIVER:-vioif}
dynamic=${RAVEN_RUMP_DYNAMIC:-0}
case "$dynamic" in
    0|1) ;;
    *) echo "rump-host: RAVEN_RUMP_DYNAMIC must be 0 or 1" >&2; exit 2 ;;
esac
case "$driver" in
    vioif|genet|bwfm|vcaudio) ;;
    *) echo "rump-host: unsupported driver component: $driver" >&2; exit 2 ;;
esac
case "$arch" in
    x86_64|aarch64) ;;
    *) echo "rump-host: unsupported architecture: $arch" >&2; exit 2 ;;
esac

donor=${RAVEN_NETBSD:-}
if [ -z "$donor" ]; then
for candidate in \
    "$root/../../../ravenbsd-resources/netbsd" \
    "$root/../../ravenbsd-resources/netbsd" \
    "$root/../ravenbsd-resources/netbsd"; do
    if [ -d "$candidate/lib/librumpuser" ] && [ -d "$candidate/sys/rump" ]; then
        donor=$candidate
        break
    fi
done
fi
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
    directory=$(rustc --print sysroot 2>/dev/null)/usr/lib/rustlib/$host/bin/gcc-ld
    [ -x "$directory/ld.lld" ] || {
        echo "rump-host: ld.lld is required" >&2
        exit 2
    }
    PATH="$directory:$PATH"
    export PATH
fi

out=$root/build/rump-host
[ "$arch" = x86_64 ] || out=$root/build/rump-host-$arch
[ "$driver" = vioif ] || out=$out-$driver
[ "$dynamic" = 0 ] || out=$out-dynamic
sysroot=$out/sysroot
inc=$out/include
src=$out/src
obj=$out/obj
bin=$out/bin/rump-host

echo "rump-host: refreshing libc"
libc_dir=${RAVEN_LIBC_DIR:-$root/build/$arch}
if [ -s "$libc_dir/libc.a" ] && [ -s "$libc_dir/crt1.o" ]; then
    echo "rump-host: reusing $libc_dir/libc.a"
else
    cargo xtask libc-pack --arch "$arch" --out "$libc_dir" >/dev/null
fi

rm -rf "$out"
mkdir -p "$sysroot/usr/include" "$sysroot/usr/lib" "$inc" "$src/rumpuser" \
    "$src/drivers" "$obj" "$out/bin" "$out/licenses"

cp -a libc/ravenlibc/include/. "$sysroot/usr/include/"
cp -a "libc/ravenlibc/arch/$arch/include/." "$sysroot/usr/include/"
cp -a libc/ravenlibc/abi/generated/include/. "$sysroot/usr/include/"
cp "$libc_dir/libc.a" "$libc_dir/crt1.o" \
    "$libc_dir/crti.o" "$libc_dir/crtn.o" "$sysroot/usr/lib/"
if [ "$dynamic" = 1 ]; then
    cp "$libc_dir/Scrt1.o" "$libc_dir/libc.so.1" "$sysroot/usr/lib/"
fi
if [ -n "${RAVEN_BUILTINS:-}" ]; then
    builtins=$RAVEN_BUILTINS
elif [ "$arch" = aarch64 ]; then
    builtins=$(clang --target=aarch64-linux-gnu --print-libgcc-file-name 2>/dev/null || true)
else
    builtins=$(clang --print-resource-dir)/usr/lib/linux/libclang_rt.builtins-$arch.a
fi
if [ ! -f "$builtins" ]; then
    echo "rump-host: missing compiler builtins: $builtins (set RAVEN_BUILTINS)" >&2
    exit 2
fi
cp "$builtins" "$sysroot/usr/lib/libclang_rt.builtins.a"

# The NetBSD runtime, taken as-is with its notices.
for file in rumpuser.c rumpuser_mem.c rumpuser_file.c rumpuser_random.c \
    rumpuser_pth.c rumpuser_errtrans.c rumpuser_sigtrans.c \
    rumpuser_int.h rumpuser_port.h; do
    cp "$donor/lib/librumpuser/$file" "$src/rumpuser/$file"
done
cp "$donor/sys/rump/include/rump/rumpuser.h" "$inc/rumpuser.h.tmp"
mkdir -p "$inc/rump"
mv "$inc/rumpuser.h.tmp" "$inc/rump/rumpuser.h"

# The host shim headers and the unmodified PCI/virtio headers.
cp -a addons/drivers/rump/include/. "$inc/"
python3 addons/drivers/rump/gen-numbers.py crates/raven-abi/src/syscall.rs \
    > "$inc/raven_host_numbers.h"
python3 addons/drivers/rump/gen-wire.py kernel/src/ipc/protocol.rs \
    > "$inc/raven_host_wire.h"
mkdir -p "$inc/dev/pci"
cp "$donor/sys/dev/pci/pcireg.h" "$inc/dev/pci/pcireg.h"
cp "$donor/sys/dev/pci/pcidevs.h" "$inc/dev/pci/pcidevs.h"
cp "$donor/sys/dev/pci/virtioreg.h" "$inc/dev/pci/virtioreg.h"
cp "$donor/sys/dev/pci/virtio_pcireg.h" "$inc/dev/pci/virtio_pcireg.h"
cp "$donor/sys/dev/pci/virtiovar.h" "$inc/dev/pci/virtiovar.h"
cp "$donor/sys/sys/queue.h" "$inc/sys/queue.h"
cp "$donor/sys/sys/null.h" "$inc/sys/null.h"

# The NetBSD virtqueue layer and the vioif driver, taken as-is.
cp "$donor/sys/dev/pci/virtio.c" "$src/drivers/virtio.c"
cp "$donor/sys/dev/pci/if_vioif.c" "$src/drivers/if_vioif.c"

cp "$root/LICENSE" "$out/licenses/BSD-3-Clause.txt"
cp addons/drivers/rump/licenses/BSD-2-Clause.txt \
    "$out/licenses/BSD-2-Clause.txt"
cp addons/drivers/rump/NOTICE "$out/NOTICE"
if [ "$driver" = genet ]; then
    python3 addons/drivers/rump/stage-driver.py "$donor" "$out" genet
    cat addons/drivers/rump/licenses/GENET-ACKNOWLEDGEMENTS.txt >> "$out/NOTICE"
fi
if [ "$driver" = bwfm ]; then
    python3 addons/drivers/rump/stage-driver.py "$donor" "$out" bwfm
    printf '#define FDT 1\n' > "$inc/opt_fdt.h"
    : > "$inc/opt_sdmmc.h"
    : > "$inc/opt_inet.h"
    : > "$inc/opt_compat_netbsd.h"
    : > "$inc/opt_aes.h"
fi

target=$arch-unknown-ravenbsd
common="--target=$target --sysroot=$sysroot -std=gnu11 -O2 -g -ffile-prefix-map=$root=/ravenbsd \
    -fno-stack-protector -fno-pic -fno-pie -ffunction-sections \
    -fdata-sections -Wno-macro-redefined -I$inc -I$src/rumpuser"
[ "$dynamic" = 0 ] || common="$common -fPIC"
rumpcflags="$common -DLIBRUMPUSER=1 -DRUMPUSER_CONFIG=1 -include stdbool.h \
    -include rumpuser_errno.h"
kerncflags="$common -ffreestanding -D_KERNEL=1 -include rump_kpi.h"
kerncflags="$kerncflags -Werror=implicit-function-declaration -Werror=incompatible-pointer-types"
if [ "$driver" = vioif ]; then
    # The 64 KiB PCI grant also holds the virtqueues and private mbufs.
    kerncflags="$kerncflags -DRUMP_NIC_TX_BUFFERS=3"
elif [ "$driver" = genet ]; then
    kerncflags="$kerncflags -DRUMP_HOST_GENET -include genet_phy.h"
elif [ "$driver" = bwfm ]; then
    kerncflags="$kerncflags -DRUMP_HOST_BWFM"
else
    kerncflags="$kerncflags -DRUMP_HOST_VCAUDIO"
fi
linkscript=$root/tests/libc/target/x86_64.ld
[ "$arch" = x86_64 ] || linkscript=$root/xtask/brush-aarch64.ld
ldflags="-static -T$linkscript -z max-page-size=4096 \
    -z common-page-size=4096 --gc-sections \
    $sysroot/usr/lib/crt1.o $sysroot/usr/lib/crti.o"
libc_link=-lc
if [ "$dynamic" = 1 ]; then
    ldflags="-pie --dynamic-linker=/usr/libexec/ld-elf.so.1 --image-base=0x400000 \
        -z max-page-size=4096 -z common-page-size=4096 --gc-sections \
        $sysroot/usr/lib/Scrt1.o $sysroot/usr/lib/crti.o"
    if [ "$driver" = bwfm ] && [ "$arch" = aarch64 ]; then
        ldflags="-z text $ldflags"
    fi
    libc_link=-l:libc.so.1
fi
[ "$driver" != bwfm ] || ldflags="-z nostart-stop-gc $ldflags"

echo "rump-host: compile NetBSD lib/librumpuser"
for file in rumpuser rumpuser_mem rumpuser_file rumpuser_random \
    rumpuser_pth rumpuser_errtrans rumpuser_sigtrans; do
    clang $rumpcflags -c "$src/rumpuser/$file.c" -o "$obj/$file.o"
done

if [ "$driver" = vcaudio ]; then
    [ "$arch:$dynamic" = aarch64:1 ] || exit 2
    python3 addons/drivers/rump/vcaudio-objects.py "$donor" "$out/netbsd"
    cat "$out/netbsd/SOURCE-LICENSES.txt" "$src"/rumpuser/* "$inc/rump/rumpuser.h" \
        "$out"/licenses/*.txt > "$out/SOURCE-LICENSES.txt"
    cat "$out/netbsd/NOTICE" > "$out/NOTICE"
    echo "NetBSD librumpuser and RavenBSD host: see SOURCE-LICENSES.txt." >> "$out/NOTICE"
    for file in kpi bus_dma callout vchiq_events vcaudio_host; do
        clang $kerncflags -c "addons/drivers/rump/src/$file.c" -o "$obj/$file.o"
    done
    python3 addons/drivers/rump/vcaudio-host.py "$out"
    target=aarch64-unknown-none-softfloat
    RUSTFLAGS="-Crelocation-model=pic --remap-path-prefix=$root=/ravenbsd" \
        cargo build --locked --release --target "$target" --target-dir "$out/bridge" \
        --manifest-path addons/drivers/rump/vcaudio-bridge/Cargo.toml
    ld.lld $ldflags -z text "$obj"/*.o "$out/netbsd/vcaudio-netbsd.o" \
        "$out/bridge/$target/release/libraven_vcaudio_bridge.a" \
        -L"$sysroot/usr/lib" $libc_link -lclang_rt.builtins \
        "$sysroot/usr/lib/crtn.o" -o "$bin"
    sha256sum "$bin"
    exit 0
fi

echo "rump-host: compile host shim and stub driver"
for file in kpi bus_dma mbuf net nic_ring nic callout device_services platform host_services virtio_glue vioif_glue \
    ioconf mainbus pci host; do
    clang $kerncflags -c "addons/drivers/rump/src/$file.c" -o "$obj/$file.o"
done
clang $kerncflags -c addons/drivers/rump/drivers/stub_pci.c \
    -o "$obj/stub_pci.o"

echo "rump-host: compile NetBSD virtqueue layer and vioif driver"
clang $kerncflags -c "$src/drivers/virtio.c" -o "$obj/virtio.o"
clang $kerncflags -c "$src/drivers/if_vioif.c" -o "$obj/if_vioif.o"
if [ "$driver" = genet ]; then
    clang $kerncflags -c addons/drivers/rump/src/genet_glue.c -o "$obj/genet_glue.o"
    for file in "$src"/genet/*.c; do
        clang $kerncflags -c "$file" -o "$obj/$(basename "$file" .c).o"
    done
fi
if [ "$driver" = bwfm ]; then
    bwfmcflags="-Iaddons/drivers/rump/bwfm-include $kerncflags -D_KERNEL_OPT=1 -D__NetBSD__=1 -DAES_BEAR64 -Wno-pointer-sign"
    clang $bwfmcflags -c addons/drivers/rump/src/sdmmc_glue.c -o "$obj/sdmmc_glue.o"
    clang $bwfmcflags -c addons/drivers/rump/src/bwfm_services.c -o "$obj/bwfm_services.o"
    clang $bwfmcflags -c addons/drivers/rump/src/bwfm_glue.c -o "$obj/bwfm_glue.o"
    clang $bwfmcflags -c addons/drivers/rump/src/bwfm_station.c -o "$obj/bwfm_station.o"
    for file in "$src"/bwfm/*.c; do
        if [ "${file##*/}" = if_bwfm_sdio.c ]; then
            clang $bwfmcflags -I"$src/bwfm" -c addons/drivers/rump/src/bwfm_transport.c \
                -o "$obj/if_bwfm_sdio.o"
            continue
        fi
        clang $bwfmcflags -c "$file" -o "$obj/$(basename "$file" .c).o"
    done
    (cd addons/wpa && OUT_DIR="$out/wpa" RAVEN_WPA_SYSROOT="$sysroot" \
        CARGO_CFG_TARGET_OS=ravenbsd CARGO_CFG_TARGET_ARCH="$arch" \
        CARGO_FEATURE_SIMULATED_AP= sh build.sh)
    cat "$out/wpa/SOURCE" "$out/wpa/NOTICE" >> "$out/NOTICE"
    rust_target=x86_64-unknown-none
    rust_flags="--cfg poly1305_force_soft --cfg chacha20_force_soft"
    if [ "$arch" = aarch64 ]; then
        rust_target=aarch64-unknown-none-softfloat
        rust_flags=""
    fi
    if [ "$dynamic" = 1 ]; then
        rust_flags="$rust_flags -C relocation-model=pic"
        if [ "$arch" = aarch64 ]; then
            # Generate core's linked code as PIC from its bitcode. The bare-metal
            # archive's native objects use absolute pointers in .rodata.
            export CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
        fi
    fi
    rust_flags="$rust_flags --remap-path-prefix=$root=/ravenbsd"
    if [ -n "${RAVEN_REMAP_CARGO:-}" ]; then
        rust_flags="$rust_flags --remap-path-prefix=$RAVEN_REMAP_CARGO=/cargo"
    fi
    RUSTFLAGS="$rust_flags" cargo build --locked --release \
        --manifest-path addons/drivers/rump/sdio-owner/Cargo.toml \
        --target "$rust_target" \
        --target-dir "$out/sdio-owner-target"
    sdio_owner_lib="$out/sdio-owner-target/$rust_target/release/libraven_sdio_owner.a"
fi

echo "rump-host: link"
extra_libs=""
[ "$driver" != bwfm ] || extra_libs="$sdio_owner_lib $out/wpa/libraven_wpa.a"
ld.lld $ldflags "$obj"/*.o $extra_libs -L"$sysroot/usr/lib" $libc_link \
    -lclang_rt.builtins "$sysroot/usr/lib/crtn.o" -o "$bin"

echo "rump-host: donor revision ${RAVEN_NETBSD_REV:-$(git -C "$(readlink -f "$donor")" rev-parse HEAD)}"
sha256sum "$bin"

RUMP_HOST_ROOT=$root RUMP_HOST_OUT=$out RUMP_HOST_DONOR=$donor \
    RUMP_HOST_ARCH=$arch \
    RUMP_HOST_DRIVER=$driver \
    RUMP_HOST_DYNAMIC=$dynamic \
    python3 - <<'PY'
import hashlib
import json
import os
import stat
import subprocess

root = os.environ["RUMP_HOST_ROOT"]
out = os.environ["RUMP_HOST_OUT"]
donor = os.environ["RUMP_HOST_DONOR"]
revision = os.environ.get("RAVEN_NETBSD_REV") or subprocess.check_output(
    ["git", "-C", os.path.realpath(donor), "rev-parse", "HEAD"], text=True
).strip()
host_revision = os.environ.get("RAVEN_RUMP_HOST_REV") or subprocess.check_output(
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
genet_inputs = os.path.join(out, "genet-inputs.json")
if os.path.exists(genet_inputs):
    for name in ("addons/drivers/rump/src/genet_glue.c",
                 "addons/drivers/rump/include/genet_phy.h",
                 "addons/drivers/rump/include/genet_mdio.h"):
        inputs.append({"kind": "host", "source": "host", "path": name,
                       "sha256": sha256(os.path.join(root, name)),
                       "revision": host_revision})
    with open(genet_inputs, encoding="utf-8") as handle:
        for item in json.load(handle):
            inputs.append(dict(item, kind="donor", source="donor", revision=revision))
bwfm_inputs = os.path.join(out, "bwfm-inputs.json")
if os.path.exists(bwfm_inputs):
    for name in ("addons/drivers/rump/src/bwfm_station.c",
                 "addons/drivers/rump/src/bwfm_transport.c",
                 "addons/wpa/build.sh", "addons/wpa/station.c",
                 "addons/wpa/runtime.c", "addons/wpa/rump.c",
                 "addons/drivers/rump/src/bwfm_glue.c",
                 "addons/drivers/rump/src/bwfm_services.c",
                 "addons/drivers/rump/src/sdmmc_glue.c",
                 "addons/drivers/rump/include/raven_bwfm.h",
                 "addons/drivers/rump/include/raven_sdmmc.h"):
        inputs.append({"kind": "host", "source": "host", "path": name,
                       "sha256": sha256(os.path.join(root, name)),
                       "revision": host_revision})
    with open(bwfm_inputs, encoding="utf-8") as handle:
        for item in json.load(handle):
            inputs.append(dict(item, kind="donor", source="donor", revision=revision))
for name in (
    "addons/drivers/rump/gen-numbers.py",
    "addons/drivers/rump/include/raven_host_syscall.h",
    "crates/raven-abi/src/syscall.rs",
):
    inputs.append({
        "kind": "host", "source": "host", "path": name,
        "sha256": sha256(os.path.join(root, name)), "revision": host_revision,
    })
for name in (
    "addons/drivers/rump/include/rump_kpi.h",
    "addons/drivers/rump/include/rump_log_line.h",
    "addons/drivers/rump/include/rumpuser_config.h",
    "addons/drivers/rump/include/rumpuser_errno.h",
    "addons/drivers/rump/include/ioconf.h",
    "addons/drivers/rump/include/sys/device.h",
    "addons/drivers/rump/include/sys/bus.h",
    "addons/drivers/rump/include/sys/systm.h",
    "addons/drivers/rump/include/sys/malloc.h",
    "addons/drivers/rump/include/sys/kernel.h",
    "addons/drivers/rump/include/sys/mutex.h",
    "addons/drivers/rump/include/sys/condvar.h",
    "addons/drivers/rump/include/sys/param.h",
    "addons/drivers/rump/include/sys/atomic.h",
    "addons/drivers/rump/include/sys/kmem.h",
    "addons/drivers/rump/include/sys/cpu.h",
    "addons/drivers/rump/include/sys/intr.h",
    "addons/drivers/rump/include/sys/evcnt.h",
    "addons/drivers/rump/include/sys/pcq.h",
    "addons/drivers/rump/include/sys/workqueue.h",
    "addons/drivers/rump/include/sys/xcall.h",
    "addons/drivers/rump/include/sys/module.h",
    "addons/drivers/rump/include/sys/paravirt_membar.h",
    "addons/drivers/rump/include/sys/sockio.h",
    "addons/drivers/rump/include/sys/syslog.h",
    "addons/drivers/rump/include/sys/mbuf.h",
    "addons/drivers/rump/include/net/if.h",
    "addons/drivers/rump/include/net/if_dl.h",
    "addons/drivers/rump/include/net/if_ether.h",
    "addons/drivers/rump/include/net/if_media.h",
    "addons/drivers/rump/include/net/bpf.h",
    "addons/drivers/rump/include/machine/bus.h",
    "addons/drivers/rump/include/dev/pci/pcivar.h",
    "addons/drivers/rump/src/kpi.c",
    "addons/drivers/rump/src/bus_dma.c",
    "addons/drivers/rump/src/mbuf.c",
    "addons/drivers/rump/src/net.c",
    "addons/drivers/rump/src/host_services.c",
    "addons/drivers/rump/src/virtio_glue.c",
    "addons/drivers/rump/src/vioif_glue.c",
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
for name in (
    "pcidevs.h", "virtioreg.h", "virtio_pcireg.h", "virtiovar.h",
    "virtio.c", "if_vioif.c",
):
    inputs.append({
        "kind": "donor",
        "source": "donor",
        "path": "sys/dev/pci/" + name,
        "sha256": sha256(os.path.join(donor, "sys/dev/pci", name)),
        "revision": revision,
    })
for name in ("queue.h", "null.h"):
    inputs.append({
        "kind": "donor",
        "source": "donor",
        "path": "sys/sys/" + name,
        "sha256": sha256(os.path.join(donor, "sys/sys", name)),
        "revision": revision,
    })
# Include every host source/header/build recipe, including local dirty inputs.
known = {item["path"] for item in inputs if item["source"] == "host"}
for base, dirs, names in os.walk(os.path.join(root, "addons/drivers/rump")):
    dirs[:] = [name for name in dirs if name != "__pycache__"]
    for name in sorted(names):
        path = os.path.join(base, name)
        relative = rel(path)
        if relative not in known:
            inputs.append({"kind": "host", "source": "host", "path": relative,
                           "sha256": sha256(path), "revision": host_revision})
for name in ("kernel/src/ipc/protocol.rs", "crates/raven-proto-net/src/ring.rs"):
    inputs.append({"kind": "host", "source": "host", "path": name,
                   "sha256": sha256(os.path.join(root, name)), "revision": host_revision})
for base, _, names in os.walk(os.path.join(out, "sysroot")):
    for name in sorted(names):
        path = os.path.join(base, name)
        inputs.append({"kind": "toolchain", "source": "host", "path": rel(path),
                       "sha256": sha256(path)})
inputs.sort(key=lambda item: (item["kind"], item["path"]))

# Ship every donor's complete notice, including the shared runtime and virtio.
with open(os.path.join(out, "SOURCE-LICENSES.txt"), "wb") as licenses:
    for item in inputs:
        if item["source"] == "donor":
            licenses.write(("\n=== " + item["path"] + " ===\n").encode())
            with open(os.path.join(donor, item["path"]), "rb") as source:
                licenses.write(source.read())

files = []
for name in ("bin/rump-host", "NOTICE", "licenses/BSD-2-Clause.txt",
             "licenses/BSD-3-Clause.txt", "SOURCE-LICENSES.txt"):
    path = os.path.join(out, name)
    mode = stat.S_IMODE(os.stat(path).st_mode)
    files.append({"path": name, "mode": "%04o" % mode, "sha256": sha256(path)})
files.sort(key=lambda item: item["path"])
for base, dirs, names in os.walk(os.path.join(out, "licenses", "netbsd")):
    dirs.sort()
    for name in sorted(names):
        path = os.path.join(base, name)
        files.append({"path": os.path.relpath(path, out),
                      "mode": "%04o" % stat.S_IMODE(os.stat(path).st_mode),
                      "sha256": sha256(path)})

manifest = {
    "schema": "ravenbsd-host-build/1",
    "package": "rump-host",
    "arch": os.environ["RUMP_HOST_ARCH"],
    "driver": os.environ["RUMP_HOST_DRIVER"],
    "dynamic": os.environ["RUMP_HOST_DYNAMIC"] == "1",
    "host_revision": host_revision,
    "donor": {"project": "netbsd", "revision": revision,
              "path": "netbsd" if os.environ.get("RAVEN_NETBSD_REV") else rel(donor)},
    "inputs": inputs,
    "files": files,
}
with open(os.path.join(out, "manifest.json"), "w", encoding="utf-8") as handle:
    json.dump(manifest, handle, indent=2, sort_keys=True)
    handle.write("\n")
print("rump-host: manifest %s/manifest.json" % (out,))
PY

echo "rump-host: built $bin"

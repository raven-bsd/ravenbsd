#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"
mode=${1:-dual}
arch=x86_64
case "$mode" in
    dual) out=build/fixtures/pi4-radio ;;
    wlan) out=build/fixtures/pi4-wlan ;;
    linux) out=build/fixtures/pi4-linux ;;
    passive) out=build/fixtures/pi4-passive ;;
    hosted) out=build/fixtures/pi4-hosted ;;
    wpa-arm64) out=build/fixtures/pi4-wpa-arm64; arch=aarch64; mode=hosted ;;
    btkbd-arm64) out=build/fixtures/pi4-btkbd-arm64; arch=aarch64; mode=keyboard ;;
    profile-arm64) out=build/fixtures/pi4-root/wlan; arch=aarch64; mode=profile ;;
    firmware-arm64) out=build/fixtures/pi4-radio-firmware; arch=aarch64; mode=firmware ;;
    *) exit 2 ;;
esac
src=tests/fixtures/pi4-radio
mkdir -p "$out"
set --
if [ "$mode" = hosted ] || [ "$mode" = keyboard ] || [ "$mode" = profile ]; then
    if [ ! -f "build/$arch/sysroot/usr/include/time.h" ]; then
        cargo xtask libc-pack --arch "$arch"
    fi
    sh addons/wpa/build.sh notice > "$out/hostap.NOTICE"
    set -- --features hosted
elif [ "$mode" = firmware ]; then
    set -- --features firmware
fi
if [ "$arch" = aarch64 ]; then
    target=aarch64-unknown-none-softfloat
    flags="-C force-frame-pointers=yes"
else
    target=x86_64-unknown-none
    # Match xtask's portable RustCrypto backends on x86_64-unknown-none.
    flags="--cfg poly1305_force_soft --cfg chacha20_force_soft -C code-model=small -C lto=no"
fi
RUSTFLAGS="$flags -C relocation-model=static -C link-arg=-T$root/userland/linker/$arch.ld" \
    cargo build --locked --manifest-path "$src/Cargo.toml" --release "$@" \
    --target "$target" --target-dir "$out/probe"
if [ "$mode" = firmware ]; then
    exec sh "$src/firmware.sh" "$out/probe/$target/release/pi4-radio-probe"
fi
if [ "$mode" = profile ]; then
    exec cp "$out/probe/$target/release/pi4-radio-probe" "$out/wlan-worker"
fi
if [ "$mode" = keyboard ]; then
    exec sh userland/servers/consd-probe/events.sh "$out" "$out/probe/$target/release/pi4-radio-probe"
fi
cargo xtask build user --arch "$arch" --release \
    -p raven-init -p raven-initfsd -p raven-devd -p raven-pcid -p virtio-net -p netd
sed 's/^provides = .*/provides = ["scheme:wlan"]/' \
    etc/services.d/devd.toml > "$out/devd.toml"
sed '/^needs = /d' etc/services.d/initfsd.toml > "$out/initfsd.toml"
sed 's/"test"/"serve", "wlan-mac=02:00:00:00:00:02"/' \
    tests/fixtures/msix-multi-nic/etc/drivers.toml > "$out/drivers.toml"
if [ "$mode" = wlan ]; then
    # Exercise an actual process exit and a fresh DMA ring on the same PCI function.
    sed -i 's/^args = .*/args = ["devd", "test"]/' "$out/devd.toml"
    sed -i 's/"serve"/"test"/;s/^cycles = 1/cycles = 2/' "$out/drivers.toml"
fi
sed 's/^needs = .*/needs = ["scheme:initfs"]/' \
    profiles/rpi4-0.1-release.d/netd.manifest > "$out/netd.toml"
cat > "$out/probe.toml" <<EOF
name = "radio-probe"
exec = "/usr/libexec/radio-probe"
args = ["radio-probe", "$mode"]
needs = ["scheme:net"]
namespace = ["net", "wlan"]
readiness = "none"
restart = "never"
EOF
echo "exit_when_exits = radio-probe" > "$out/svcd.conf"
set --
if [ "$mode" = hosted ]; then
    set -- "/usr/share/licenses/hostap=$out/hostap.NOTICE:0644"
    # Keep the backing virtio device out of netd's NIC discovery.
    sed -i 's/scheme:wlan/scheme:air/' "$out/devd.toml"
    sed -i 's/"serve"/"serve", "simulated-air"/' "$out/drivers.toml"
    # Run an unrelated service first, while both endpoints are live and
    # the WLAN ring and first console byte are still unclaimed.
    cat > "$out/ungranted.toml" <<EOF
name = "ungranted"
exec = "/usr/libexec/radio-probe"
args = ["radio-probe", "ungranted"]
needs = ["scheme:wlan", "scheme:btkbd", "scheme:air"]
namespace = ["wlan", "btkbd", "air"]
readiness = "exit"
restart = "never"
EOF
    set -- "$@" "/etc/services.d/ungranted.toml=$out/ungranted.toml:0644"
    sed -i 's/"nic", //;s/"scheme:initfs"/"scheme:initfs", "scheme:wlan", "ungranted"/' "$out/netd.toml"
    # This fixture supplies the console consumer in place of the real consd.
    sed -i 's/^name = .*/name = "consd"/;s/"scheme:net"/"scheme:net", "scheme:btkbd"/;s/^namespace = .*/namespace = ["net", "wlan"]/' "$out/probe.toml"
    echo 'namespace_exact = ["btkbd"]' >> "$out/probe.toml"
    echo "exit_when_exits = consd" > "$out/svcd.conf"
    for service in wlan btkbd; do
        needs='"scheme:initfs"'
        if [ "$service" = wlan ]; then needs='"scheme:air"'; fi
        cat > "$out/$service.toml" <<EOF
name = "$service"
exec = "/usr/libexec/radio-probe"
args = ["radio-probe", "$service-sim"]
needs = [$needs]
provides = ["scheme:$service"]
readiness = "scheme"
restart = "never"
EOF
        if [ "$service" = wlan ]; then echo 'namespace_exact = ["air"]' >> "$out/$service.toml"; fi
        set -- "$@" "/etc/services.d/$service.toml=$out/$service.toml:0644"
    done
fi
user=build/$arch/user
pf=profiles/0.1.0-ufs.d/pf.conf
if [ "$mode" = passive ]; then
    # Only the two point-to-point Linux guest addresses may initiate this test.
    {
        echo 'pass in quick on eth0 inet proto tcp from 10.0.2.2 to 10.0.2.15 port 8443 keep state'
        echo 'pass in quick on wlan0 inet proto tcp from 10.0.3.2 to 10.0.3.15 port 8443 keep state'
        cat "$pf"
    } > "$out/pf.conf"
    pf=$out/pf.conf
fi
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$user/raven-init:0755" \
    "/usr/libexec/initfsd=$user/raven-initfsd:0755" \
    "/etc/services.d/initfsd.toml=$out/initfsd.toml:0644" \
    "/etc/pf.conf=$pf:0644" \
    "/usr/libexec/pcid=$user/raven-pcid:0755" \
    "/usr/libexec/devd=$user/raven-devd:0755" \
    "/usr/libexec/virtio-net=$user/virtio-net:0755" \
    "/usr/libexec/netd=$user/netd:0755" \
    "/usr/libexec/radio-probe=$out/probe/$target/release/pi4-radio-probe:0755" \
    "/etc/services.d/pcid.toml=etc/services.d/pcid.toml:0644" \
    "/etc/services.d/devd.toml=$out/devd.toml:0644" \
    "/etc/services.d/netd.toml=$out/netd.toml:0644" \
    "/etc/services.d/radio-probe.toml=$out/probe.toml:0644" \
    "/etc/drivers.toml=$out/drivers.toml:0644" \
    "/etc/svcd.conf=$out/svcd.conf:0644" "$@"

#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"
mode=${1:?ready or absent}
out=build/fixtures/usb-startup-$mode
mkdir -p "$out"
target=x86_64-unknown-none
target_dir=${CARGO_TARGET_DIR:-target}
RUSTFLAGS="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld" \
    cargo build -q -p raven-init -p usb-hid -p pi4-xhci -p raven-usb-startup-fixture --target "$target" --release
cat > "$out/kbd.toml" <<'EOF'
name = "usb-hid"
exec = "/usr/libexec/usb-hid"
provides = ["scheme:kbd"]
readiness = "scheme"
restart = "never"
EOF
cat > "$out/gate.toml" <<'EOF'
name = "usb-boot"
exec = "/usr/libexec/pi4-xhci"
args = ["pi4-xhci", "boot-wait"]
needs = ["scheme:kbd", "producer"]
readiness = "exit"
restart = "never"
required = false
EOF
cat > "$out/getty.toml" <<'EOF'
name = "getty"
exec = "/usr/bin/probe"
needs = ["usb-boot"]
restart = "never"
EOF
cat > "$out/producer.toml" <<EOF
name = "producer"
exec = "/usr/bin/probe"
args = ["probe", "$mode"]
needs = ["scheme:kbd"]
readiness = "exit"
restart = "never"
EOF
if [ "$mode" = ready ]; then
    sed -i 's/"ready"/"publish"/' "$out/producer.toml"
else
    # No producer at all; the unknown optional need is dropped by the service graph.
    sed -i 's/\["scheme:kbd", "producer"\]/["scheme:kbd"]/' "$out/gate.toml"
    echo 'enable = false' >> "$out/producer.toml"
fi
echo 'exit_when_exits = "getty"' > "$out/svcd.conf"
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$target_dir/$target/release/raven-init:0755" \
    "/usr/libexec/usb-hid=$target_dir/$target/release/usb-hid:0755" \
    "/usr/libexec/pi4-xhci=$target_dir/$target/release/pi4-xhci:0755" \
    "/usr/bin/probe=$target_dir/$target/release/usb-startup-probe:0755" \
    "/etc/services.d/kbd.toml=$out/kbd.toml:0644" \
    "/etc/services.d/gate.toml=$out/gate.toml:0644" \
    "/etc/services.d/getty.toml=$out/getty.toml:0644" \
    "/etc/services.d/producer.toml=$out/producer.toml:0644" \
    "/etc/svcd.conf=$out/svcd.conf:0644"

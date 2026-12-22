#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"
out=${1:-build/fixtures/console-events}
radio=${2:-}
mkdir -p "$out"
target=aarch64-unknown-none-softfloat
RUSTFLAGS="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld" \
    cargo build --release --target "$target" -p raven-init -p usb-hid -p raven-consd -p raven-consd-probe
cat > "$out/kbd.toml" <<'EOF'
name = "usb-hid"
exec = "/sbin/usb-hid"
provides = ["scheme:kbd"]
readiness = "scheme"
restart = "never"
EOF
cat > "$out/consd.toml" <<'EOF'
name = "consd"
exec = "/sbin/consd"
needs = ["scheme:kbd"]
provides = ["scheme:tty"]
readiness = "scheme"
restart = "never"
EOF
cat > "$out/probe.toml" <<'EOF'
name = "probe"
exec = "/bin/probe"
args = ["probe", "events"]
needs = ["scheme:tty", "scheme:kbd"]
readiness = "exit"
restart = "never"
EOF
echo 'exit_when_exits = "probe"' > "$out/svcd.conf"
set --
if [ -n "$radio" ]; then
    cat > "$out/btkbd.toml" <<'EOF'
name = "btkbd"
exec = "/sbin/radio-probe"
args = ["radio-probe", "btkbd-events"]
provides = ["scheme:btkbd"]
readiness = "scheme"
restart = "never"
EOF
    sed -i 's/^needs = .*/needs = ["scheme:kbd", "scheme:btkbd"]/' "$out/consd.toml"
    echo 'args = ["consd", "btkbd"]' >> "$out/consd.toml"
    echo 'namespace_exact = ["btkbd"]' >> "$out/consd.toml"
    sed -i 's/"events"/"events", "btkbd"/' "$out/probe.toml"
    set -- "/sbin/radio-probe=$radio:0755" "/etc/services.d/btkbd.toml=$out/btkbd.toml" \
        "/usr/share/licenses/hostap=$out/hostap.NOTICE:0644"
fi
bin=${CARGO_TARGET_DIR:-$root/target}/$target/release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" "/init=$bin/raven-init" "/sbin/usb-hid=$bin/usb-hid" \
    "/sbin/consd=$bin/raven-consd" "/bin/probe=$bin/raven-consd-probe" \
    "/etc/services.d/kbd.toml=$out/kbd.toml" \
    "/etc/services.d/consd.toml=$out/consd.toml" \
    "/etc/services.d/probe.toml=$out/probe.toml" \
    "/etc/svcd.conf=$out/svcd.conf" "$@"

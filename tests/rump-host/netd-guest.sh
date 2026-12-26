#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"
order=${1:-deny}
case "$order" in
    deny) out=build/fixtures/rump-netd-arm64 ;;
    early|late|absent) out=build/fixtures/hostname-$order ;;
    *) exit 2 ;;
esac
mkdir -p "$out"
package=build/rump-host-aarch64-genet-dynamic
sysroot=$root/$package/sysroot
flags="--target=aarch64-unknown-ravenbsd --sysroot=$sysroot -ffreestanding -fno-stack-protector -fno-pie -ffunction-sections -fdata-sections -Iaddons/drivers/rump/include -I$package/include"
clang $flags -c tests/rump-host/netd-guest.c -o "$out/guest.o"
clang $flags -c addons/drivers/rump/src/nic_ring.c -o "$out/ring.o"
lld=$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld/ld.lld
"$lld" -static -Txtask/brush-aarch64.ld -z max-page-size=4096 --gc-sections \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
    "$out/guest.o" "$out/ring.o" -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
    "$sysroot/usr/lib/crtn.o" -o "$out/service"
cat > "$out/pcid.toml" <<'EOF'
name = "pcid"
exec = "/sbin/nic-fixture"
provides = ["scheme:nic"]
readiness = "scheme"
grants = ["root"]
restart = "never"
EOF
if [ "$order" = deny ]; then
    cat > "$out/sysd.toml" <<'EOF'
name = "sysd"
exec = "/sbin/nic-fixture"
args = ["nic-fixture", "deny-hostname"]
provides = ["scheme:sys"]
readiness = "scheme"
restart = "never"
EOF
cat > "$out/netd.toml" <<'EOF'
name = "netd"
exec = "/sbin/netd"
args = ["netd", "nic", "dhcp-first"]
needs = ["scheme:nic", "scheme:initfs", "scheme:sys"]
provides = ["scheme:net"]
readiness = "scheme"
restart = "never"
EOF
cat > "$out/proof.toml" <<'EOF'
name = "proof"
exec = "/sbin/nic-fixture"
args = ["nic-fixture", "proof"]
needs = ["netd"]
namespace = ["proof"]
readiness = "exit"
restart = "never"
EOF
    set -- "/etc/services.d/sysd.toml=$root/$out/sysd.toml:0644"
else
    # Keep the Pi netd manifest intact. Force order using only its providers.
    cp profiles/pi4-release.d/netd.manifest "$out/netd.toml"
    printf 'args = ["nic-fixture", "%s"]\n' "$order" >> "$out/pcid.toml"
    needs='"netd"'
    set --
    if [ "$order" != absent ]; then
        needs='"netd", "sysd"'
        if [ "$order" = late ]; then
            sed 's/^needs = .*/needs = ["logd", "netd"]/' etc/services.d/sysd.toml > "$out/sysd.toml"
        else
            cp etc/services.d/sysd.toml "$out/sysd.toml"
        fi
        set -- "/etc/services.d/sysd.toml=$root/$out/sysd.toml:0644" \
            "/sbin/sysd=$root/build/aarch64/user/raven-sysd:0755"
    fi
    if [ "$order" = early ]; then
        echo 'needs = ["initfsd", "sysd"]' >> "$out/pcid.toml"
    else
        echo 'needs = ["initfsd"]' >> "$out/pcid.toml"
    fi
    cat > "$out/proof.toml" <<EOF
name = "proof"
exec = "/sbin/nic-fixture"
args = ["nic-fixture", "proof", "$order"]
needs = [$needs]
namespace = ["proof"]
readiness = "exit"
restart = "never"
EOF
fi
# These are the already-built Pi image executables, not fixture-specific netd code.
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" "/init=$root/build/aarch64/user/raven-init:0755" \
    "/sbin/nic-fixture=$root/$out/service:0755" \
    "/sbin/netd=$root/build/aarch64/user/netd:0755" \
    "/sbin/initfsd=$root/build/aarch64/user/raven-initfsd:0755" \
    "/sbin/logd=$root/build/aarch64/user/raven-logd:0755" \
    "/etc/services.d/logd.toml=$root/etc/services.d/logd.toml:0644" \
    "/etc/services.d/initfsd.toml=$root/etc/services.d/initfsd.toml:0644" \
    "/etc/services.d/pcid.toml=$root/$out/pcid.toml:0644" \
    "$@" \
    "/etc/raven/conf.d/network.toml=$root/profiles/network-config-test-dhcp/network.toml:0644" \
    "/etc/services.d/netd.toml=$root/$out/netd.toml:0644" \
    "/etc/services.d/proof.toml=$root/$out/proof.toml:0644" \
    "/etc/pf.conf=$root/profiles/0.1.0-ufs.d/pf.conf:0644" \
    "/etc/svcd.conf=$root/tests/fixtures/pi4-platd/etc/svcd.conf:0644" \
    "/usr/lib/libc.so.1=$root/build/aarch64/libc.so.1:0755" \
    "/usr/libexec/ld-elf.so.1=$root/build/aarch64/ld-elf.so.1:0755"

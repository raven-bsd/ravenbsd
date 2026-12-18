#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=$1
case "$arch" in
    x86_64) target=x86_64-unknown-none; cpu_flag=-mno-red-zone ;;
    aarch64) target=aarch64-unknown-none-softfloat; cpu_flag=-mgeneral-regs-only ;;
    *) exit 2 ;;
esac
out="$root/build/fixtures/module/$arch"
mkdir -p "$out"
dtrace=addons/dtrace
engine=$dtrace/freebsd/sys/cddl/contrib/opensolaris/uts/common/dtrace
sh "$dtrace/build-kernel-objects.sh" "$arch" "$out"
"${CC:-clang}" --target="$arch-unknown-none" "$cpu_flag" -O2 -ffreestanding -fPIE \
    -fno-omit-frame-pointer -fno-optimize-sibling-calls \
    -fno-stack-protector -fno-unwind-tables -fno-asynchronous-unwind-tables \
    -I"$dtrace/compat/kernel" -I"$engine" -I"$dtrace/freebsd/sys/cddl/compat/opensolaris" \
    -I"$dtrace/freebsd/sys" -I"$dtrace/freebsd/sys/cddl/contrib/opensolaris/common/util" \
    -Icrates/raven-module/include -idirafter libc/ravenlibc/include \
    -c tests/fixtures/module/fixture.c \
    -o "$out/fixture-entry.o"
"${CC:-clang}" --target="$arch-unknown-none" "$cpu_flag" -O2 -ffreestanding -fPIE \
    -fno-stack-protector -fno-unwind-tables -fno-asynchronous-unwind-tables \
    -I"$dtrace/compat/kernel" -idirafter libc/ravenlibc/include \
    -c tests/fixtures/module/cdev.c -o "$out/cdev-test.o"
"${CC:-clang}" --target="$arch-unknown-none" "$cpu_flag" -O2 -ffreestanding -fPIE \
    -fno-stack-protector -fno-unwind-tables -fno-asynchronous-unwind-tables \
    -I"$dtrace/compat/kernel" -Icrates/raven-module/include -idirafter libc/ravenlibc/include \
    -c tests/fixtures/module/kmem.c -o "$out/kmem-test.o"
"${LD_LLD:-ld.lld}" -r -o "$out/fixture.o" "$out/fixture-entry.o" \
    "$out/dtrace_xoroshiro128_plus.o" "$out/atomic.o" "$out/cdev.o" "$out/cdev-test.o" \
    "$out/usercopy.o" "$out/cpuvar.o" "$out/kmem.o" "$out/kmem-test.o" "$out/modctl.o" \
     "$out/cred.o" "$out/callout.o" "$out/diagnostic.o" "$out/printf.o" "$out/taskq.o" \
     "$out/eventhandler.o" "$out/preload.o" "$out/random.o" "$out/unr.o" \
      "$out/registers.o" "$out/engine_lifecycle.o" "$out/kernel_stack.o" "$out/user_stack.o" \
      "$out/probe_args.o"

# RFC 8032 test vector 1. This public seed has no production authority.
python3 - "$out" <<'PY'
import hashlib
import pathlib
import sys

out = pathlib.Path(sys.argv[1])
seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc4" "4449c5697b326919703bac031cae7f60")
public_key = bytes.fromhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
digest = hashlib.sha256((out / "fixture.o").read_bytes()).digest()
(out / "seed").write_bytes(seed)
(out / "policy").write_bytes((1).to_bytes(4, "little") + public_key + digest + b"fixture")
PY

build_id=module-fixture-v1
build_hash=$(printf '%s' "$build_id" | sha256sum | cut -d ' ' -f 1)
rm -f -- "$out/fixture.rko"
cargo run -q --locked -p raven-modsign -- \
    fixture 1 "$build_hash" 1 "$out/seed" "$out/fixture.o" "$out/fixture.rko"
cargo run -q --locked -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" /boot/modules/fixture.rko="$out/fixture.rko" \
    /boot/dtrace.dof=tests/fixtures/module/anonymous.dof
python3 - "$out" <<'PY'
import pathlib
import sys

out = pathlib.Path(sys.argv[1])
package = bytearray((out / "fixture.rko").read_bytes())
package[-1] ^= 1
(out / "tampered.rko").write_bytes(package)
PY
cargo run -q --locked -p raven-initfs --features std --example mkinitfs -- \
    "$out/tampered-initfs.img" /boot/modules/fixture.rko="$out/tampered.rko"
RAVEN_BOOT_MODULE_POLICY="$out/policy" RAVEN_BUILD_ID="$build_id" \
    RUSTFLAGS='-C relocation-model=static -C force-frame-pointers=yes --cfg curve25519_dalek_backend="serial"' \
    cargo build --locked -q -p raven-kernel --features boot-modules --target "$target" --target-dir "$out/target"

#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# QEMU-only opt-in module. Same public test vector and policy format as
# tests/fixtures/module/build.sh. No deployment key or release kernel.
set -eu
arch=${RAVEN_QT_ARCH:?}
case "$arch" in
    x86_64) target=x86_64-unknown-none ;;
    aarch64) target=aarch64-unknown-none-softfloat ;;
    *) exit 2 ;;
esac
out="$PWD/build/fixtures/exec-traced/$arch"
mkdir -p "$out"
E06_TRACE=1 sh tests/fixtures/exec-file/build.sh
cargo xtask initfs --arch "$arch" --profile libc-test
objects=$(mktemp -d "$out/objects.XXXXXXXX")
trap 'rm -rf -- "$objects"' EXIT
sh addons/dtrace/build-kernel-objects.sh "$arch" "$objects" "$PWD/build/$arch/sysroot"
"${LD_LLD:-ld.lld}" -r -o "$out/engine.o" "$objects"/*.o
python3 - "$out" <<'PY'
import hashlib, pathlib, sys
out = pathlib.Path(sys.argv[1])
# RFC 8032, test vector 1.
seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
public = bytes.fromhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
digest = hashlib.sha256((out/"engine.o").read_bytes()).digest()
(out/"test-seed").write_bytes(seed)
(out/"policy").write_bytes((1).to_bytes(4, "little") + public + digest + b"dtrace")
PY
build_id=e06-qtest-only
build_hash=$(printf '%s' "$build_id" | sha256sum | cut -d ' ' -f 1)
rm -f -- "$out/dtrace.rko"
cargo run -q --locked -p raven-modsign -- \
    dtrace 1 "$build_hash" 1 "$out/test-seed" "$out/engine.o" "$out/dtrace.rko"
cargo run -q --locked -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" --base "build/$arch/initfs.img" "/boot/modules/dtrace.rko=$out/dtrace.rko:0444"
RAVEN_BOOT_MODULE_POLICY="$out/policy" RAVEN_BUILD_ID="$build_id" \
    RUSTFLAGS='-C relocation-model=static -C force-frame-pointers=yes --cfg curve25519_dalek_backend="serial"' \
    cargo build --locked -q -p raven-kernel --features boot-modules --target "$target" \
    --target-dir "$out/target"
cp "$out/target/$target/debug/raven-kernel" "$out/kernel"
sha256sum "$out/kernel" "$out/dtrace.rko" "$out/initfs.img"

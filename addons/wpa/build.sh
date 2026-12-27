#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
# Extract the pinned NetBSD hostap 2.11 tree without editing the donor.
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
donor=${RAVEN_NETBSD:-}
if [ -z "$donor" ]; then
    for base in ../../.. ../.. ..; do
        path="$root/$base/ravenbsd-resources/netbsd"
        if [ -d "$path/external/bsd/wpa/dist" ]; then donor=$path; break; fi
    done
fi
test -n "$donor" || { echo "Set RAVEN_NETBSD to the NetBSD git checkout" >&2; exit 1; }
tree=5e0f77109747a104000f640029b2e94f9b66a504
if [ "${1:-}" = notice ]; then
    git -C "$donor" show "$tree:README"
    git -C "$donor" show "$tree:COPYING"
    exit 0
fi
out=${OUT_DIR:?}
mkdir -p "$out"
dist=${RAVEN_WPA_DIST:-}
if [ -z "$dist" ]; then
    dist=$out/dist
    mkdir -p "$dist"
    git -C "$donor" archive "$tree" > "$out/source.tar"
    tar -xf "$out/source.tar" -C "$dist"
fi
src=$dist/src
cat "$dist/README" "$dist/COPYING" > "$out/NOTICE"
printf 'NetBSD external/bsd/wpa/dist git tree %s\n' "$tree" > "$out/SOURCE"
units="station runtime rsn_supp/wpa rsn_supp/wpa_ie rsn_supp/pmksa_cache
    common/wpa_common common/ieee802_11_common utils/common utils/wpabuf
    crypto/md5 crypto/md5-internal crypto/sha1 crypto/sha1-internal crypto/sha1-prf crypto/sha1-pbkdf2
    crypto/sha256 crypto/sha256-internal crypto/sha256-prf
    crypto/aes-internal crypto/aes-internal-enc crypto/aes-internal-dec
    crypto/aes-unwrap crypto/aes-wrap crypto/aes-omac1"
if [ -n "${CARGO_FEATURE_SIMULATED_AP:-}" ]; then
    units="$units ap ap/wpa_auth_ie ap/pmksa_cache_auth"
fi
set -- -O2 -ffunction-sections -fdata-sections -fno-strict-aliasing "-ffile-prefix-map=$root=/ravenbsd" \
    -I"$src" -I"$src/utils" -DCONFIG_NO_STDOUT_DEBUG -DCONFIG_NO_WPA_MSG \
    -DCONFIG_NO_HOSTAPD_LOGGER -DCONFIG_NO_RANDOM_POOL -DCONFIG_NO_RC4 \
    -DCONFIG_SHA256 -DCONFIG_CRYPTO_INTERNAL -DCONFIG_NO_RADIUS
if [ -n "${CARGO_FEATURE_SIMULATED_AP:-}" ]; then set -- "$@" -DRAVEN_SIMULATED_AP; fi
if [ "$CARGO_CFG_TARGET_OS" = ravenbsd ]; then
    test -z "${CARGO_FEATURE_SIMULATED_AP:-}"
    units="$units rump"
    set -- "$@" --target="$CARGO_CFG_TARGET_ARCH-unknown-ravenbsd" \
        --sysroot="$RAVEN_WPA_SYSROOT" -fPIC -fno-stack-protector \
        -Dbswap_16=__builtin_bswap16 -Dbswap_32=__builtin_bswap32 -Dbswap_64=__builtin_bswap64
elif [ "$CARGO_CFG_TARGET_OS" = none ]; then
    arch=$CARGO_CFG_TARGET_ARCH
    units="$units guest"
    set -- "$@" --target="$arch-unknown-ravenbsd" --sysroot="$root/build/$arch/sysroot" \
        -Dbswap_16=__builtin_bswap16 -Dbswap_32=__builtin_bswap32 -Dbswap_64=__builtin_bswap64 \
        -Dmalloc=rsn_malloc -Dfree=rsn_free -Dcalloc=rsn_calloc -Dstrlen=rsn_strlen \
        -Dsnprintf=rsn_no_log -Dvsnprintf=rsn_no_vlog -Dabort=rsn_abort \
        -ffreestanding -fno-stack-protector -fno-pie
    if [ "$arch" = aarch64 ]; then set -- "$@" -mgeneral-regs-only; fi
else
    units="$units utils/os_unix"
fi
rm -f "$out/libraven_wpa.a"
for unit in $units; do
    case "$unit" in
        */*) file=$src/$unit.c ;;
        *) file=$unit.c ;;
    esac
    obj=$out/$(echo "$unit" | tr / _).o
    clang "$@" -c "$file" -o "$obj"
    ar rcs "$out/libraven_wpa.a" "$obj"
done

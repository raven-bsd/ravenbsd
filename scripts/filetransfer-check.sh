#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S870: assert the file-transfer add-on build and image staging.
#
# The UFS and release roots are dynamic (DR-74), so scp, sftp, sftp-server and
# openrsync must be PIE programs with the Raven loader interpreter and shared
# dependencies. A static build, or a profile that does not stage a built tool,
# is the regression this check catches before an image is called a capability.
#
# Usage:
#   sh scripts/filetransfer-check.sh [--arch x86_64|aarch64] [BUILD_DIR]
#   sh scripts/filetransfer-check.sh --arch x86_64 --image ESP --disk ROOT \
#       [--accel kvm|tcg] [--smp N]
#
# BUILD_DIR is the OpenSSH add-on staging directory (default build/ssh/<arch>).
# With --image/--disk the script additionally boots the 0.1.0-ufs pair and runs
# the host/guest transfer proof; the static assertions always run first.
# Exit 0 only when every assertion passes.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
arch=x86_64
build_dir=
image=
disk=
accel=kvm
smp=2
out=

PASS=0
FAIL=0

usage() {
    cat <<'EOF'
usage: sh scripts/filetransfer-check.sh [--arch x86_64|aarch64] [BUILD_DIR]
       sh scripts/filetransfer-check.sh [--arch x86_64|aarch64] --image ESP --disk ROOT
                                        [--accel kvm|tcg] [--smp N] [--out DIR]
EOF
}

die() {
    echo "filetransfer-check: $*" >&2
    exit 2
}

ok() {
    PASS=$((PASS + 1))
    echo "ok: $*"
}

bad() {
    FAIL=$((FAIL + 1))
    echo "FAIL: $*"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --arch) arch=${2:?--arch needs a value}; shift 2 ;;
        --image) image=${2:?--image needs a value}; shift 2 ;;
        --disk) disk=${2:?--disk needs a value}; shift 2 ;;
        --accel) accel=${2:?--accel needs a value}; shift 2 ;;
        --smp) smp=${2:?--smp needs a value}; shift 2 ;;
        --out) out=${2:?--out needs a value}; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        -*) die "unknown argument $1" ;;
        *) build_dir=$1; shift ;;
    esac
done

case "$arch" in
    x86_64|aarch64) ;;
    *) die "unsupported arch $arch (x86_64 or aarch64)" ;;
esac
case "$accel" in
    kvm|tcg) ;;
    *) die "unsupported accelerator $accel (kvm or tcg)" ;;
esac
case "$smp" in
    ''|*[!0-9]*) die "--smp must be a positive integer" ;;
esac
if [ "$smp" -lt 1 ]; then
    die "--smp must be at least 1"
fi
if [ -z "$build_dir" ]; then
    build_dir=build/ssh/$arch
fi
command -v readelf >/dev/null 2>&1 || die "readelf is required"

# `readelf -d` on a static ELF prints "There is no dynamic section"; that is the
# exact static regression, not a missing tool.
dynamic_section() {
    ! readelf -d "$1" 2>/dev/null | grep -q 'There is no dynamic section'
}

needed() {
    readelf -d "$1" 2>/dev/null | grep -q "Shared library: \[$2\]"
}

interpreter() {
    readelf -l "$1" 2>/dev/null | grep -q "Requesting program interpreter: $2"
}

check_program() {
    label=$1
    path=$2
    if [ ! -f "$path" ]; then
        bad "$label: $path is missing"
        return
    fi
    if ! dynamic_section "$path"; then
        bad "$label: static ELF (no dynamic section)"
        return
    fi
    ok "$label: dynamic section"
    if file "$path" 2>/dev/null | grep -q 'pie executable'; then
        ok "$label: PIE executable"
    else
        bad "$label: file does not report a PIE executable"
    fi
    if needed "$path" libc.so.1; then
        ok "$label: NEEDED libc.so.1"
    else
        bad "$label: no NEEDED libc.so.1"
    fi
    if interpreter "$path" /usr/libexec/ld-elf.so.1; then
        ok "$label: INTERP /usr/libexec/ld-elf.so.1"
    else
        bad "$label: no INTERP /usr/libexec/ld-elf.so.1"
    fi
}

# True only when one [[initfs.files]] block carries both the exact source and
# the exact target, so a misplaced mapping cannot satisfy two separate greps.
block_stages() {
    awk -v want_src="$2" -v want_path="$3" '
        function flush() {
            if (src && dst) found = 1
            src = 0
            dst = 0
        }
        /^\[\[/ { flush() }
        index($0, "src = \"" want_src "\"") > 0 { src = 1 }
        index($0, "path = \"" want_path "\"") > 0 { dst = 1 }
        END { flush(); exit(found ? 0 : 1) }
    ' "$1"
}

stage_profile() {
    profile=$1
    src=$2
    target=$3
    label=$4
    if [ ! -f "$profile" ]; then
        bad "$label: $profile is missing"
        return
    fi
    if block_stages "$profile" "$src" "$target"; then
        ok "$label: $profile stages $src -> $target"
    else
        bad "$label: $profile does not stage $src -> $target"
    fi
}

for program in bin/scp bin/sftp libexec/sftp-server; do
    check_program "${program##*/}" "$build_dir/$program"
done

openrsync=build/filetransfer/$arch/openrsync
check_program openrsync "$openrsync"

stage_profile profiles/0.1.0-ufs.d/15-ssh.toml "build/ssh/{arch}/bin/scp" /usr/bin/scp "ufs scp"
stage_profile profiles/0.1.0-ufs.d/15-ssh.toml "build/ssh/{arch}/bin/sftp" /usr/bin/sftp "ufs sftp"
stage_profile profiles/0.1.0-ufs.d/15-ssh.toml "build/ssh/{arch}/libexec/sftp-server" /usr/libexec/sftp-server "ufs sftp-server"
stage_profile profiles/release.d/85-ssh.toml "build/ssh/{arch}/bin/scp" /usr/bin/scp "release scp"
stage_profile profiles/release.d/85-ssh.toml "build/ssh/{arch}/bin/sftp" /usr/bin/sftp "release sftp"
stage_profile profiles/release.d/85-ssh.toml "build/ssh/{arch}/libexec/sftp-server" /usr/libexec/sftp-server "release sftp-server"
stage_profile profiles/0.1.0-ufs.d/16-filetransfer.toml "build/filetransfer/{arch}/openrsync" /usr/bin/openrsync "ufs openrsync"
stage_profile profiles/release.d/86-filetransfer.toml "build/filetransfer/{arch}/openrsync" /usr/bin/openrsync "release openrsync"

# GPL rsync is never staged by this ticket; only the ISC openrsync is.
if grep -R -E 'src = "[^"]*/rsync/|path = "/usr/bin/rsync"' \
    profiles/0.1.0-ufs.d profiles/release.d >/dev/null 2>&1; then
    bad "GPL rsync input is staged"
else
    ok "only openrsync is staged (no GPL rsync)"
fi

if [ -n "$image" ] || [ -n "$disk" ]; then
    [ -n "$image" ] && [ -n "$disk" ] || die "--image and --disk are both required for the boot proof"
    if [ "$FAIL" -ne 0 ]; then
        echo "filetransfer-check: static checks failed; not booting" >&2
        exit 1
    fi
    if [ -z "$out" ]; then
        out=build/filetransfer/proof-$arch
    fi
    python3 "$root/tests/fixtures/filetransfer/transfer.py" \
        --arch "$arch" --accel "$accel" --smp "$smp" \
        --image "$image" --disk "$disk" --out "$out" || bad "boot transfer proof failed"
fi

echo "filetransfer-check: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

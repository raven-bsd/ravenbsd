#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K704 0.1.0-ufs unprivileged SSH remote-command gate.
#
# Build (or reuse a stamped build of) the exact `0.1.0-ufs` image, boot it on the
# K194 tap, and run the host/guest checks in tests/fixtures/ssh-raven/check.py:
# `ssh raven@<guest> /bin/ls /`, the same command as root, and an interactive
# `ssh -tt raven@<guest>` PTY login. Logs and hashes go to the K704 evidence
# directory in ravenbsd-prjmgmt; nothing is written into the product tree
# except the build directory.
#
# Exit codes: 0 pass; 2 setup; 3 image build; 10 boot; 11 sshd; 12 raven
# command; 13 root command; 14 interactive PTY.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/.." && pwd)
arch=x86_64
profile=0.1.0-ufs
image=${RAVEN_SSH_IMAGE:-$root/build/qtest/ssh-raven.img}
root_image=${RAVEN_SSH_ROOT:-$root/build/$arch/$profile-root.img}
stamp=${RAVEN_SSH_STAMP:-$image.stamp}
password=${RAVEN_SSH_PASSWORD:-raven}
explicit=0
if [ -n "${RAVEN_SSH_IMAGE:-}" ]; then
    explicit=1
fi

for tool in qemu-system-x86_64 ssh python3 sha256sum; do
    command -v "$tool" >/dev/null 2>&1 || {
        echo "ssh-raven-check: $tool is required" >&2
        exit 2
    }
done
python3 -c 'import pexpect' >/dev/null 2>&1 || {
    echo "ssh-raven-check: the python3 pexpect module is required" >&2
    exit 2
}

evidence=${RAVEN_EVIDENCE_DIR:-}
if [ -z "$evidence" ]; then
    probe=$root
    while [ "$probe" != "/" ]; do
        if [ -d "$probe/ravenbsd-prjmgmt/tickets" ]; then
            evidence=$probe/ravenbsd-prjmgmt/tickets/evidence/artifacts/K704
            break
        fi
        probe=$(dirname "$probe")
    done
fi
[ -n "$evidence" ] || {
    echo "ssh-raven-check: cannot locate ravenbsd-prjmgmt; set RAVEN_EVIDENCE_DIR" >&2
    exit 2
}
mkdir -p "$evidence"

if [ "$(id -u)" -eq 0 ]; then
    SUDO=
else
    sudo -n true 2>/dev/null || {
        echo "ssh-raven-check: root is required for the K194 tap (passwordless sudo unavailable)" >&2
        exit 2
    }
    SUDO="sudo -n"
fi

head=$(git -C "$root" rev-parse HEAD)
build=0
if [ "$explicit" -eq 0 ]; then
    if ! git -C "$root" diff --quiet || ! git -C "$root" diff --cached --quiet; then
        build=1
    fi
    if [ ! -f "$image" ] || [ ! -f "$root_image" ] || [ ! -f "$stamp" ]; then
        build=1
    else
        s_head=
        s_esp=
        s_root=
        read -r s_head s_esp s_root <"$stamp" || true
        [ "$s_head" = "$head" ] || build=1
        [ "$(sha256sum "$image" | cut -d ' ' -f 1)" = "$s_esp" ] || build=1
        [ "$(sha256sum "$root_image" | cut -d ' ' -f 1)" = "$s_root" ] || build=1
    fi
fi
if [ "$explicit" -eq 1 ]; then
    for path in "$image" "$root_image"; do
        [ -f "$path" ] || {
            echo "ssh-raven-check: explicit image not found: $path" >&2
            exit 2
        }
    done
fi

if [ "$build" -eq 1 ]; then
    command -v cargo >/dev/null 2>&1 || {
        echo "ssh-raven-check: cargo is required for the image build" >&2
        exit 2
    }
    mkdir -p "$(dirname -- "$image")"
    echo "ssh-raven-check: building $profile for $head (log: $evidence/image-build.log)" >&2
    set +e
    timeout 900 cargo xtask image --arch "$arch" --profile "$profile" --output "$image" \
        >"$evidence/image-build.log" 2>&1
    code=$?
    set -e
    if [ "$code" -ne 0 ]; then
        echo "ssh-raven-check: image build failed or timed out (exit $code);" >&2
        echo "ssh-raven-check: see $evidence/image-build.log" >&2
        exit 3
    fi
    printf '%s %s %s\n' "$head" \
        "$(sha256sum "$image" | cut -d ' ' -f 1)" \
        "$(sha256sum "$root_image" | cut -d ' ' -f 1)" >"$stamp"
fi

up=0
down() {
    if [ "$up" -eq 1 ]; then
        $SUDO sh "$root/scripts/qemu-net.sh" down >/dev/null 2>&1 || true
        up=0
    fi
}
trap down EXIT HUP INT TERM

contract=$($SUDO sh "$root/scripts/qemu-net.sh" up) || {
    echo "ssh-raven-check: cannot bring up the K194 tap" >&2
    exit 2
}
up=1
tap=$(printf '%s\n' "$contract" | sed -n 's/^tap=\([^ ]*\).*/\1/p' | head -n 1)
guest=$(printf '%s\n' "$contract" | sed -n 's/.* guest=\([^ ]*\).*/\1/p' | head -n 1)
[ -n "$tap" ] || {
    echo "ssh-raven-check: the tap helper did not report a tap device" >&2
    exit 2
}
guest=${guest:-10.0.2.15}

python3 "$root/tests/fixtures/ssh-raven/check.py" \
    --image "$image" \
    --root-image "$root_image" \
    --evidence-dir "$evidence" \
    --tap "$tap" \
    --guest "$guest" \
    --password "$password"

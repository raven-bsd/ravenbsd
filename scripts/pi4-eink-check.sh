#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Host verification for the Pi 4 E-Ink software readiness packet.
#
# It checks the source-bound profile, rebuilds and re-verifies the staged image binaries and
# manifest, runs the fake-panel UC8179 test (fmt, clippy, nextest), and checks that the owner
# packet prints the flash/boot/fetch/refresh/photo/hash and failure/rollback steps. No SPI device,
# no serial port and no panel are opened; no board result is claimed.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
cd "$root"

# The management checkout is a sibling of the product checkout in the canonical workspace; the
# caller may override it for a minion clone.
: "${RAVEN_MGMT_ROOT:=$root/../ravenbsd-prjmgmt}"
export RAVEN_MGMT_ROOT

profile=profiles/pi4-eink.d/10-eink.toml
fixture=tests/fixtures/einkd-panel
host_target=build/fixtures/einkd-panel/host-target

fail() {
    printf 'pi4-eink-check: FAIL: %s\n' "$*" >&2
    exit 1
}

[ -f "$profile" ] || fail "missing $profile"
grep -Fq 'src = "build/fixtures/einkd-image/einkd"' "$profile" ||
    fail "profile does not stage the source-bound einkd"
grep -Fq 'src = "build/fixtures/einkd-image/spi0d"' "$profile" ||
    fail "profile does not stage the source-bound spi0d"
grep -Fq 'path = "/etc/einkd-image.manifest"' "$profile" ||
    fail "profile does not stage the source/hash manifest"
if grep -Fq '../ravenbsd-rpi/build/' "$profile"; then
    fail "profile still stages a prebuilt BSP path"
fi
printf 'pi4-eink-check: profile binds build/fixtures/einkd-image\n'

timeout 300 sh tests/fixtures/einkd-image/build.sh ||
    fail "source-bound image staging failed"
timeout 60 sh tests/fixtures/einkd-image/build.sh --check ||
    fail "image manifest revision/tree/hash check failed"
printf 'pi4-eink-check: image source and binary hashes verified\n'

timeout 120 sh "$fixture/build.sh" --stage ||
    fail "fake-panel source staging failed"
CARGO_TARGET_DIR="$host_target" timeout 300 cargo fmt \
    --manifest-path "$fixture/Cargo.toml" -- --check ||
    fail "fake-panel fmt check failed"
CARGO_TARGET_DIR="$host_target" timeout 300 cargo clippy \
    --manifest-path "$fixture/Cargo.toml" --all-targets -- -D warnings ||
    fail "fake-panel clippy failed"
CARGO_TARGET_DIR="$host_target" timeout 300 cargo nextest run \
    --manifest-path "$fixture/Cargo.toml" --status-level=fail ||
    fail "fake-panel nextest failed"
rm -f "$fixture/Cargo.lock"
printf 'pi4-eink-check: fake-panel UC8179 sequence passed\n'

timeout 60 sh scripts/pi4-eink-evidence.sh --check ||
    fail "owner packet host check failed"
dry_run=$(timeout 60 sh scripts/pi4-eink-evidence.sh --dry-run) ||
    fail "owner packet dry run failed"
for token in flash boot "network fetch" "einkd --once" photo "SHA-256" "failure/rollback"; do
    printf '%s\n' "$dry_run" | grep -Fqi "$token" ||
        fail "owner packet is missing: $token"
done
printf 'pi4-eink-check: owner packet steps and rollback verified\n'
printf 'pi4-eink-check: PASSED\n'

#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Reproducible Pi 4 E-Ink image build.
#
# This is the image entry point for the E-Ink board run: it stages einkd/spi0d from the pinned
# ravenbsd-rpi revision, verifies the recorded revision/tree and the staged binary SHA-256 values,
# then builds the pi4-eink image. A source or hash mismatch fails before the image is assembled.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
cd "$root"

sh tests/fixtures/einkd-image/build.sh
sh tests/fixtures/einkd-image/build.sh --check

exec cargo xtask image --arch aarch64 --platform pi4 --profile pi4-eink --output build/fixtures/pi4-eink.img

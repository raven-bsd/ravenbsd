#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Capture UART evidence independently of deployment. No disk discovery.
set -eu
cd "$(dirname "$0")/.."
device=/dev/ttyUSB0
image=build/images/ravenbsd-pi4.img
baud=115200
log=
check=1
mode=capture
while [ "$#" -gt 0 ]; do
    case "$1" in
        -d|--device) device=${2:?TTY}; shift 2 ;;
        -i|--image) image=${2:?IMAGE}; shift 2 ;;
        -l|--log) log=${2:?LOG}; shift 2 ;;
        -b|--baud) baud=${2:?BAUD}; shift 2 ;;
        -c|--check) mode=check; shift ;;
        --no-check) check=0; shift ;;
        --markers) exec cat tests/fixtures/pi4-bringup/expected-sequence.txt ;;
        --grade) mode=grade; shift ;;
        -h|--help)
            echo 'pi4-serial.sh [--check | --markers | --grade -l LOG | [-d TTY] [-l LOG] [-b BAUD] [-i IMAGE] [--no-check]]'
            exit 0 ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
done
if [ "$mode" = grade ]; then
    sh scripts/board-pi4-check.sh --log "${log:?provide -l LOG}"
    failed=0
    while IFS=' ' read -r gate marker; do
        case "$gate" in ''|'#'*) continue ;; esac
        grep -Fq -- "$marker" "$log" || { echo "missing $gate: $marker"; failed=1; }
    done < tests/fixtures/pi4-release/gate-markers.txt
    if grep -Eiq 'panic|EXCEPTION|login: .*incorrect|login: .*failed|ping: .*timeout' "$log"; then
        echo 'Failure marker in transcript' >&2
        exit 1
    fi
    exit "$failed"
fi
if [ "$check" = 1 ] || [ "$mode" = check ]; then
    case "${image##*/}" in
        ravenbsd-pi4.img) profile=pi4 ;;
        ravenbsd-rpi4-0.1-release.img) profile=rpi4-0.1-release ;;
        *) echo "Unknown Pi 4 distribution: $image" >&2; exit 1 ;;
    esac
    [ "$image" -ef "build/images/ravenbsd-$profile.img" ] || {
        echo 'Expected the published Pi 4 image. Use --no-check only for separate fixture captures.' >&2
        exit 1
    }
    make verify PROFILE="$profile"
    echo 'pi4-manifest: PASSED'
fi
[ "$mode" != check ] || exit 0
image_sha=missing
if [ -f "$image" ]; then
    image_sha=$(sha256sum "$image")
    image_sha=${image_sha%% *}
fi
log=${log:-build/pi4/$image_sha.log}
[ -c "$device" ] || { echo "UART unavailable: $device" >&2; exit 1; }
[ ! -e "$log" ] || [ -f "$log" ] || exit 1
mkdir -p "$(dirname "$log")"
{
    echo '# Pi 4 serial capture'
    echo "# started: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo "# host: $(uname -srm)"
    echo "# commit: $(git rev-parse HEAD)"
    echo "# image: $image"
    echo "# image sha256: $image_sha"
    echo "# device: $device at $baud 8N1"
} >> "$log"
stty -F "$device" raw "$baud" cs8 -cstopb -parenb -crtscts -echo
capture() {
    if command -v picocom >/dev/null 2>&1; then
        picocom -q -b "$baud" -d 8 -p n -s 1 --imap lfcrlf "$device"
    else
        cat "$device"
    fi
}
trap 'printf "# stopped: %s\n" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" >> "$log"' EXIT
trap 'exit 0' INT TERM
echo "Logging to $log (Ctrl-C to stop)" >&2
capture | awk '{
    cmd = "date -u +%Y-%m-%dT%H:%M:%SZ"
    cmd | getline stamp
    close(cmd)
    print stamp, $0
    fflush()
}' | tee -a "$log"

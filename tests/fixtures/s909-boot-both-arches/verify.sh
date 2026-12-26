#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S909: judge the durable evidence of the final both-architecture boot gate. The runner
# copies every qtest JSON and serial log into one directory; this script rejects a missing
# result, a non-pass result, a non-empty unmatched/forbidden list, a missing contract line,
# a forbidden serial line, or a serial from another Candidate. It is the red/green/mutation
# subject of the ticket: a failed boot and a wrong Candidate both make it fail.

set -eu

dir=
candidate=
while [ $# -gt 0 ]; do
    case "$1" in
        --dir)
            dir=${2:?--dir needs a value}
            shift 2
            ;;
        --candidate)
            candidate=${2:?--candidate needs a value}
            shift 2
            ;;
        *)
            echo "s909-boot-both-arches-verify: unknown argument: $1" >&2
            exit 2
            ;;
    esac
done

fail() {
    echo "s909-boot-both-arches-verify: $*" >&2
    exit 1
}

[ -n "$dir" ] || fail "--dir is required"
[ -d "$dir" ] || fail "evidence directory not found: $dir"
[ -n "$candidate" ] || fail "--candidate is required"

short=$(git rev-parse --short "$candidate" 2>/dev/null) ||
    fail "candidate is not a commit in this repository: $candidate"

require_regex() {
    file=$1
    pattern=$2
    label=$3
    if ! grep -Eq "$pattern" "$file"; then
        fail "$label: serial has no line matching $pattern"
    fi
}

require_fixed() {
    file=$1
    pattern=$2
    label=$3
    if ! grep -Fq "$pattern" "$file"; then
        fail "$label: serial has no line containing $pattern"
    fi
}

check_case() {
    file=$1
    case_name=$2
    arch=$3
    json=$dir/$file.json
    log=$dir/$file.log

    [ -f "$json" ] || fail "$file: missing $json"
    [ -f "$log" ] || fail "$file: missing $log"
    grep -Fq "\"case\": \"$case_name\"" "$json" || fail "$file: JSON case is not $case_name"
    grep -Fq "\"arch\": \"$arch\"" "$json" || fail "$file: JSON arch is not $arch"
    grep -Fq '"result": "pass"' "$json" || fail "$file: result is not pass"
    grep -Fq '"unmatched": []' "$json" || fail "$file: unmatched list is not empty"
    grep -Fq '"forbidden_hits": []' "$json" || fail "$file: forbidden_hits list is not empty"

    require_fixed "$log" "RavenBSD kernel 0.1 ($arch) $short " "$file"
    if grep -Fq "$short-dirty" "$log"; then
        fail "$file: serial carries a dirty build id"
    fi
    if grep -Eqi 'panic|EXCEPTION|SegmentOutsideUserRange|bad ELF|getty failed|command not found' "$log"; then
        fail "$file: serial contains a forbidden line"
    fi
    if [ "$case_name" != dynamic-userland ]; then
        grep -qi 'login:' "$log" || fail "$file: serial has no login prompt"
    fi
    require_fixed "$log" "raven# " "$file"

    case "$case_name" in
        release-login | release-login-kvm4)
            require_regex "$log" '^init exited \(0\)$' "$file"
            require_regex "$log" '^RavenBSD \S+ 0\.1 RavenBSD 0\.1 \(\S+\) #' "$file"
            ;;
        aarch64-ufs-login)
            require_regex "$log" '^root:x:0:0:root:/root:/usr/bin/brush$' "$file"
            require_regex "$log" '^power: poweroff$' "$file"
            ;;
        dynamic-userland)
            require_regex "$log" '^date: selftest ok$' "$file"
            require_regex "$log" '^ps: selftest ok$' "$file"
            require_regex "$log" '^init exited \(0\)$' "$file"
            ;;
        s909-boot-both-arches)
            require_regex "$log" '^date: selftest ok$' "$file"
            require_regex "$log" '^root:x:0:0:root:/root:/usr/bin/brush$' "$file"
            require_regex "$log" '^power: poweroff$' "$file"
            ;;
        *)
            fail "$file: no contract for case $case_name"
            ;;
    esac
}

check_case release-login release-login x86_64
check_case release-login-kvm4 release-login-kvm4 x86_64
check_case aarch64-ufs-login aarch64-ufs-login aarch64
check_case dynamic-userland dynamic-userland x86_64
check_case s909-boot-both-arches-x86_64 s909-boot-both-arches x86_64
check_case s909-boot-both-arches-aarch64 s909-boot-both-arches aarch64

echo "s909-boot-both-arches-verify: PASS candidate=$candidate cases=6"

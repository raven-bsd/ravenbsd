#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S865: independent clean-clone release build and hash comparison.
#
# Usage:
#   sh scripts/repro-release-build.sh --prepare [--ref origin/master] [--work DIR]
#   sh scripts/repro-release-build.sh --build
#   sh scripts/repro-release-build.sh --compare <accepted-candidate-dir>
#
# --prepare creates a fresh clone of the selected ref outside the product tree and records the
# commit, the full rustc/cargo versions, the rust-toolchain.toml SHA-256 and the exact build
# command. --build builds the release image from that clone with a new CARGO_TARGET_DIR, builds
# every add-on binary from source and writes an artifact manifest. --compare checks the
# kernel, loader, userland initfs and release image SHA-256 against an accepted candidate
# manifest; any difference names the exact file and both hashes.
#
# The default work tree is /tmp/opencode/s865-repro-build. It is removed and recreated by
# --prepare, and never points into the product build/ directory.
#
# Exit: 0 pass; 1 build/compare failure; 2 bad invocation or missing prerequisite.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
cd "$root"

work=${S865_WORK:-/tmp/opencode/s865-repro-build}
arch=x86_64
profile=release
ref=origin/master
repo=$root
mode=
accepted=

usage() {
    sed -n '6,22p' "$0" | sed 's/^# \{0,1\}//'
}

die() {
    echo "repro-release-build: $*" >&2
    exit 2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --prepare | --build) mode=$1 ;;
        --compare)
            [ $# -ge 2 ] || die "--compare needs an accepted-candidate directory"
            mode=$1
            accepted=$2
            shift
            ;;
        --arch)
            [ $# -ge 2 ] || die "--arch needs a value"
            arch=$2
            shift
            ;;
        --profile)
            [ $# -ge 2 ] || die "--profile needs a value"
            profile=$2
            shift
            ;;
        --ref)
            [ $# -ge 2 ] || die "--ref needs a value"
            ref=$2
            shift
            ;;
        --repo)
            [ $# -ge 2 ] || die "--repo needs a value"
            repo=$2
            shift
            ;;
        --work)
            [ $# -ge 2 ] || die "--work needs a value"
            work=$2
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *) die "unknown argument: $1" ;;
    esac
    shift
done

[ -n "$mode" ] || { usage >&2; exit 2; }

case "$work" in
    /tmp/*) ;;
    *) die "work directory must be under /tmp (got $work)" ;;
esac

sha256_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        die "sha256sum or shasum is required"
    fi
}

# The add-on names whose generated files the profile stages from build/<addon>/.
profile_addons() {
    clone=$1
    {
        for file in "$clone/profiles/$profile.toml" "$clone/profiles/$profile.d"/*.toml; do
            [ -f "$file" ] || continue
            sed -n 's/^[[:space:]]*src[[:space:]]*=[[:space:]]*"build\/\([^\/{}"]*\)\/.*/\1/p' "$file"
        done
    } | sort -u | while IFS= read -r addon; do
        [ -n "$addon" ] || continue
        [ -f "$clone/addons/$addon/build.sh" ] || continue
        printf '%s\n' "$addon"
    done
}

artifact_paths() {
    printf 'build/%s/kernel.elf\n' "$arch"
    printf 'build/%s/loader.efi\n' "$arch"
    printf 'build/%s/initfs.img\n' "$arch"
    printf 'build/%s/ravenbsd-%s.img\n' "$arch" "$arch"
}

manifest_hash() {
    manifest=$1
    path=$2
    awk -v want="$path" '$2 == want { print $1; exit }' "$manifest"
}

do_prepare() {
    [ -d "$repo/.git" ] || die "repo is not a git tree: $repo"
    commit=$(git -C "$repo" rev-parse --verify "$ref^{commit}") ||
        die "cannot resolve ref $ref in $repo"
    epoch=$(git -C "$repo" show -s --format=%ct "$commit")

    rm -rf "$work"
    mkdir -p "$work/logs"
    clone=$work/clone

    git clone --shared --no-checkout "$repo" "$clone" >"$work/logs/clone.log" 2>&1 ||
        die "git clone failed (see $work/logs/clone.log)"
    git -C "$clone" checkout --detach "$commit" >>"$work/logs/clone.log" 2>&1 ||
        die "git checkout $commit failed (see $work/logs/clone.log)"

    [ "$(git -C "$clone" rev-parse HEAD)" = "$commit" ] ||
        die "clone HEAD does not match $commit"
    [ -z "$(git -C "$clone" status --porcelain)" ] ||
        die "clone is not clean after checkout"
    [ ! -e "$clone/build" ] ||
        die "fresh clone unexpectedly contains build/ output"

    [ -f "$clone/rust-toolchain.toml" ] || die "clone has no rust-toolchain.toml"
    rustc_version=$(rustc -Vv 2>&1) || die "rustc is required"
    cargo_version=$(cargo -V 2>&1) || die "cargo is required"
    toolchain_sha=$(sha256_file "$clone/rust-toolchain.toml")
    product_toolchain=$root/rust-toolchain.toml
    if [ -f "$product_toolchain" ] && [ "$repo" = "$root" ]; then
        [ "$(sha256_file "$product_toolchain")" = "$toolchain_sha" ] ||
            die "clone rust-toolchain.toml differs from the product toolchain"
    fi

    addons=$(profile_addons "$clone")
    printf '%s\n' "$addons" >"$work/addons.txt"

    {
        printf '%s\n' "$rustc_version"
        printf '%s\n' "$cargo_version"
        printf 'rust_toolchain_sha256=%s\n' "$toolchain_sha"
    } >"$work/toolchain.txt"

    build_command="make -C $clone image ARCH=$arch PROFILE=$profile"
    {
        printf 'commit=%s\n' "$commit"
        printf 'ref=%s\n' "$ref"
        printf 'arch=%s\n' "$arch"
        printf 'profile=%s\n' "$profile"
        printf 'source_date_epoch=%s\n' "$epoch"
        printf 'build_path=%s\n' "$clone"
        printf 'rustc_release=%s\n' "$(printf '%s\n' "$rustc_version" | sed -n 's/^release: //p')"
        printf 'rustc_host=%s\n' "$(printf '%s\n' "$rustc_version" | sed -n 's/^host: //p')"
        printf 'cargo=%s\n' "$cargo_version"
        printf 'rust_toolchain_sha256=%s\n' "$toolchain_sha"
        printf 'build_command=%s\n' "$build_command"
        printf 'addons=%s\n' "$(printf '%s' "$addons" | tr '\n' ',')"
    } >"$work/meta.txt"

    : >"$work/addons-before.txt"
    if [ -d "$clone/build" ]; then
        find "$clone/build" -type f -print | sort >"$work/addons-before.txt"
    fi
    [ ! -s "$work/addons-before.txt" ] ||
        die "fresh clone already has staged build output (stale add-on risk)"

    echo "repro-release-build: prepared clone=$clone"
    echo "repro-release-build: commit=$commit epoch=$epoch"
    echo "repro-release-build: rustc=$(printf '%s\n' "$rustc_version" | sed -n 's/^release: //p') cargo=$cargo_version"
    echo "repro-release-build: toolchain_sha256=$toolchain_sha"
    echo "repro-release-build: addons=${addons:-none}"
}

read_meta() {
    [ -f "$work/meta.txt" ] || die "no prepared work tree at $work; run --prepare first"
    commit=$(sed -n 's/^commit=//p' "$work/meta.txt")
    epoch=$(sed -n 's/^source_date_epoch=//p' "$work/meta.txt")
    image_profile=$(sed -n 's/^profile=//p' "$work/meta.txt")
    image_arch=$(sed -n 's/^arch=//p' "$work/meta.txt")
    [ "$image_profile" = "$profile" ] ||
        die "prepared profile $image_profile differs from --profile $profile"
    [ "$image_arch" = "$arch" ] ||
        die "prepared arch $image_arch differs from --arch $arch"
    clone=$work/clone
    [ -d "$clone/.git" ] || die "prepared clone is missing at $clone"
}

do_build() {
    read_meta
    target=$work/cargo-target
    rm -rf "$target"
    [ ! -e "$target" ] || die "cannot create a fresh CARGO_TARGET_DIR at $target"

    : >"$work/build.log"
    before=$work/addons-before-check.txt
    : >"$before"
    if [ -d "$clone/build" ]; then
        find "$clone/build" -type f -print | sort >"$before"
    fi
    [ ! -s "$before" ] ||
        die "staged build output exists before the build (stale add-on risk)"

    # Build each staged add-on from source. The clone has no build/ directory, so no prebuilt
    # binary can be reused; the add-on script writes a fresh one and the log names it.
    if [ -s "$work/addons.txt" ]; then
        while IFS= read -r addon; do
            [ -n "$addon" ] || continue
            log=$work/logs/addon-$addon.log
            echo "repro-release-build: building addon $addon" | tee -a "$work/build.log"
            if ! env CARGO_TARGET_DIR="$target" CARGO_INCREMENTAL=0 \
                SOURCE_DATE_EPOCH="$epoch" \
                sh "$clone/addons/$addon/build.sh" --arch "$arch" >"$log" 2>&1; then
                echo "repro-release-build: addon $addon build FAILED (see $log)" >&2
                tail -n 20 "$log" >&2
                exit 1
            fi
            cat "$log" >>"$work/build.log"
        done <"$work/addons.txt"
    fi

    echo "repro-release-build: building image $image_arch/$image_profile" | tee -a "$work/build.log"
    if ! env CARGO_TARGET_DIR="$target" CARGO_INCREMENTAL=0 \
        RAVEN_USER_RELEASE=1 SOURCE_DATE_EPOCH="$epoch" \
        make -C "$clone" image ARCH="$image_arch" PROFILE="$image_profile" \
        >"$work/logs/image.log" 2>&1; then
        echo "repro-release-build: image build FAILED (see $work/logs/image.log)" >&2
        tail -n 20 "$work/logs/image.log" >&2
        exit 1
    fi
    cat "$work/logs/image.log" >>"$work/build.log"

    mkdir -p "$work/out"
    manifest=$work/out/manifest.txt
    : >"$manifest"
    for path in $(artifact_paths); do
        file=$clone/$path
        [ -f "$file" ] || {
            echo "repro-release-build: expected artifact is missing: $path" >&2
            exit 1
        }
        printf '%s  %s\n' "$(sha256_file "$file")" "$path" >>"$manifest"
    done
    cp "$work/meta.txt" "$work/out/meta.txt"
    cp "$work/toolchain.txt" "$work/out/toolchain.txt"

    # Record the binaries each add-on produced and prove at least one exists per add-on.
    addons_after=$work/out/addons-after.txt
    : >"$addons_after"
    if [ -s "$work/addons.txt" ]; then
        while IFS= read -r addon; do
            [ -n "$addon" ] || continue
            count=0
            find "$clone/build/$addon" -type f -print 2>/dev/null | sort | while IFS= read -r file; do
                printf '%s  %s\n' "$(sha256_file "$file")" "${file#"$clone"/}" >>"$addons_after"
            done
            count=$(find "$clone/build/$addon" -type f 2>/dev/null | wc -l | tr -d ' ')
            [ "$count" -gt 0 ] || {
                echo "repro-release-build: add-on $addon produced no binary" >&2
                exit 1
            }
        done <"$work/addons.txt"
    fi

    echo "repro-release-build: PASS manifest=$manifest"
    while IFS= read -r line; do
        echo "  $line"
    done <"$manifest"
}

do_compare() {
    read_meta
    manifest=$work/out/manifest.txt
    [ -f "$manifest" ] || die "no build manifest at $manifest; run --build first"
    accepted_manifest=$accepted/manifest.txt
    if [ ! -f "$accepted_manifest" ]; then
        accepted_manifest=$accepted/SHA256SUMS
    fi
    [ -f "$accepted_manifest" ] ||
        die "accepted candidate has no manifest.txt or SHA256SUMS: $accepted"

    if [ -f "$accepted/meta.txt" ]; then
        accepted_commit=$(sed -n 's/^commit=//p' "$accepted/meta.txt")
        if [ -n "$accepted_commit" ] && [ "$accepted_commit" != "$commit" ]; then
            echo "repro-release-build: FAIL accepted candidate commit $accepted_commit != clean clone commit $commit" >&2
            exit 1
        fi
    fi

    failed=0
    for path in $(artifact_paths); do
        expected=$(manifest_hash "$accepted_manifest" "$path")
        actual=$(manifest_hash "$manifest" "$path")
        if [ -z "$expected" ]; then
            echo "repro-release-build: FAIL accepted candidate has no $path" >&2
            failed=1
        elif [ -z "$actual" ]; then
            echo "repro-release-build: FAIL clean build has no $path" >&2
            failed=1
        elif [ "$expected" != "$actual" ]; then
            echo "repro-release-build: FAIL $path expected=$expected actual=$actual" >&2
            failed=1
        else
            echo "repro-release-build: match $path sha256=$actual"
        fi
    done

    [ "$failed" -eq 0 ] || exit 1
    echo "repro-release-build: PASS commit=$commit accepted=$accepted"
}

case "$mode" in
    --prepare) do_prepare ;;
    --build) do_build ;;
    --compare) do_compare ;;
esac

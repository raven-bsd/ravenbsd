#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# usage: toolchain/build.sh [--dry-run] [--stage 1|2]
#
# Fetch the pinned Rust source tarball, verify its SHA-256, apply the reviewed
# RavenBSD patch series and package the distribution images without installing.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
TOOLCHAIN=$ROOT/toolchain
BUILD=$ROOT/build
SRC=$BUILD/toolchain-src

stage=${TOOLCHAIN_STAGE:-1}
dry_run=0
while [ $# -gt 0 ]; do
	case $1 in
		--dry-run)
			dry_run=1
			shift
			;;
		--stage)
			shift
			stage=${1:-}
			shift
			;;
		--stage=*)
			stage=${1#--stage=}
			shift
			;;
		-h|--help)
			printf 'usage: %s [--dry-run] [--stage 1|2]\n' "$0"
			exit 0
			;;
		*)
			printf 'error: unknown argument: %s\n' "$1" >&2
			exit 2
			;;
	esac
done

case $stage in
	1|2) ;;
	*)
		printf 'error: --stage must be 1 or 2, got `%s`\n' "$stage" >&2
		exit 2
		;;
esac

version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$TOOLCHAIN/rust-version")
hash=$(sed -n 's/^sha256 = "\(.*\)"/\1/p' "$TOOLCHAIN/rust-version")
archive=rustc-$version-src.tar.xz
url=https://static.rust-lang.org/dist/$archive
out=$ROOT/target/toolchain-$version
bundle=$out/raven-toolchain-$version.tgz

show() {
	printf '+ %s\n' "$*"
}

require() {
	if ! command -v "$1" >/dev/null 2>&1; then
		printf 'error: missing host prerequisite: %s\n' "$1" >&2
		printf 'install it and rerun `make toolchain`\n' >&2
		exit 1
	fi
}

manifest() {
	{
		printf 'version=%s\n' "$version"
		printf 'archive-sha256=%s\n' "$hash"
		for patch in "$TOOLCHAIN"/patches/*.patch; do
			printf 'patch=%s %s\n' "${patch##*/}" \
				"$(sha256sum "$patch" | awk '{print $1}')"
		done
	} | sha256sum | awk '{print $1}'
}

fingerprint=$(manifest)
if [ -e "$SRC" ] && [ "$(cat "$SRC/.raven-toolchain-source" 2>/dev/null || true)" != "$fingerprint" ]; then
	SRC=$BUILD/toolchain-src-$fingerprint
fi

if [ "$dry_run" -eq 1 ]; then
	show "download $url (sha256 $hash)"
	show "verify sha256 of $BUILD/$archive"
	show "extract $BUILD/$archive into $SRC if needed"
	for patch in "$TOOLCHAIN"/patches/*.patch; do
		show "patch -d $SRC -p1 --forward < $patch"
	done
	show "(cd $SRC && BOOTSTRAP_SKIP_TARGET_SANITY=1 ./x.py --config $TOOLCHAIN/bootstrap.toml dist --stage $stage rustc cargo rust-std)"
	show "package $bundle"
	exit 0
fi

# Host prerequisites.  The toolchain build uses the host's standard Rust
# bootstrap and host C toolchain; neither becomes part of the RavenBSD scaffold.
require rustc
require gzip
require sha256sum
require tar
require xz
require patch
require python3
require cc
require git
if ! command -v curl >/dev/null 2>&1 && ! command -v wget >/dev/null 2>&1; then
	printf 'error: missing host prerequisite: curl or wget\n' >&2
	exit 1
fi

stage0=$(cd "$ROOT" && rustc --version | awk '{print $2}')
if [ "$stage0" != "$version" ]; then
	printf 'error: stage0 rustc is %s, pinned release is %s\n' "$stage0" "$version" >&2
	printf 'run from the repository root so rust-toolchain.toml selects the pinned toolchain\n' >&2
	exit 1
fi

mkdir -p "$BUILD"

if [ ! -f "$BUILD/$archive" ]; then
	printf 'toolchain: downloading %s\n' "$url"
	download=$(mktemp "$BUILD/$archive.XXXXXX")
	if command -v curl >/dev/null 2>&1; then
		curl -fL --output "$download" "$url"
	else
		wget -O "$download" "$url"
	fi
	mv "$download" "$BUILD/$archive"
fi

actual=$(sha256sum "$BUILD/$archive" | awk '{print $1}')
if [ "$actual" != "$hash" ]; then
	printf 'error: sha256 mismatch for %s: expected %s, got %s\n' \
		"$archive" "$hash" "$actual" >&2
	exit 1
fi
printf 'toolchain: archive sha256 ok (%s)\n' "$hash"

src_stamp="$SRC/.raven-toolchain-source"
if [ -f "$src_stamp" ] && [ "$(cat "$src_stamp")" = "$fingerprint" ] \
	&& [ -d "$SRC/library" ]; then
	printf 'toolchain: reusing patched source at %s\n' "$SRC"
else
	fresh=$(mktemp -d "$BUILD/toolchain-src.XXXXXX")
	tar -xJf "$BUILD/$archive" --strip-components=1 -C "$fresh"
	for patch in "$TOOLCHAIN"/patches/*.patch; do
		printf 'toolchain: applying %s\n' "${patch##*/}"
		patch -d "$fresh" -p1 --forward < "$patch"
	done
	printf '%s\n' "$fingerprint" > "$fresh/.raven-toolchain-source"
	mv -T "$fresh" "$SRC"
fi

# The aarch64 std build also compiles compiler-rt C sources. Bootstrap passes the
# target's `CC` to the cc crate, so point it at the host cross compiler when one
# is installed (see toolchain/README.md, "Cross compiler").
if [ -z "${CC_aarch64_unknown_ravenbsd:-}" ]; then
	for cc in aarch64-linux-gnu-gcc aarch64-unknown-linux-gnu-gcc; do
		if command -v "$cc" >/dev/null 2>&1; then
			export CC_aarch64_unknown_ravenbsd=$cc
			if command -v aarch64-linux-gnu-ar >/dev/null 2>&1; then
				export AR_aarch64_unknown_ravenbsd=aarch64-linux-gnu-ar
			fi
			break
		fi
	done
fi

# The stage0 compiler does not know the target that the patched source adds;
# the stage1 compiler built from this tree does, so only the sanity pre-check
# is skipped.
printf 'toolchain: building stage %s for %s\n' "$stage" "$bundle"
(
	cd "$SRC"
	BOOTSTRAP_SKIP_TARGET_SANITY=1 ./x.py --config "$TOOLCHAIN/bootstrap.toml" \
		dist --stage "$stage" rustc cargo rust-std
)

# Pinned Rust's dist step prepares relocatable component trees before compression.
images=$SRC/build/tmp/tarball
host=$(rustc -vV | sed -n 's/^host: //p')
compiler=$images/rustc/$host/image
cargo=$images/cargo/$host/image
if [ ! -x "$compiler/bin/rustc" ] || [ ! -x "$cargo/bin/cargo" ]; then
	printf 'error: missing rustc or cargo distribution image for %s\n' "$host" >&2
	exit 1
fi
set -- -C "$compiler" . -C "$cargo" .
for target in "$host" x86_64-unknown-ravenbsd aarch64-unknown-ravenbsd; do
	image=$images/rust-std/$target/image
	if ! ls "$image/lib/rustlib/$target/lib"/libstd-*.rlib >/dev/null 2>&1; then
		printf 'error: missing rust-std distribution image for %s\n' "$target" >&2
		exit 1
	fi
	set -- "$@" -C "$image" .
done

mkdir -p "$out"
part=$(mktemp "$out/.raven-toolchain.XXXXXX")
tar -czf "$part" "$@"
gzip -t "$part"
chmod 644 "$part"
if [ -e "$bundle" ]; then
	previous=$(mktemp -d "$BUILD/previous-toolchain.XXXXXX")
	cp -p "$bundle" "$previous/"
	printf 'toolchain: previous archive preserved in %s\n' "$previous"
fi
mv -T "$part" "$bundle"
printf '%s\n' "$bundle"

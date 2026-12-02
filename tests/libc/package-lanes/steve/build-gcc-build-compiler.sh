#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build a host-native GCC 14 "build compiler" for the Canadian cross that
# produces the gcc package. GCC's target libraries are compiled by
# CC_FOR_TARGET; the package's own xgcc is linked against the Raven sysroot and
# cannot run on the build machine, so the target libraries are compiled by this
# host compiler. It is a real GCC of the same source, so it defines the complete
# __LIBGCC_* target ABI macro set, including the GCC 14-only DWARF and bitint
# entries that the host gcc-11 cannot provide.
#
# Prints the directory containing the target wrappers on success.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
out=${K600_LANE_OUT:-/media/bo/Rustworx/work/k600-build}
packages=${K600_LANE_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
arch=${K600_LANE_ARCH:-x86_64}
sysroot=${K600_SYSROOT:-$root/build/$arch/sysroot}
jobs=${K600_GCC_BUILD_JOBS:-$(nproc 2>/dev/null || echo 4)}
version=14.2.0
prefix=$out/host-gcc/prefix
bin=$out/host-gcc/bin
gcc=$prefix/bin/gcc
tarball=$packages/gcc/gcc-14_14.2.0.orig.tar.gz
nested=gcc-14-14.2.0/gcc-14.2.0-dfsg.tar.xz
work=$out/host-gcc

if [ -x "$gcc" ] && [ "$("$gcc" --version 2>/dev/null | head -1)" = "gcc (GCC) $version" ] \
    && "$gcc" -fbuilding-libgcc -dM -E -x c /dev/null 2>/dev/null \
        | grep -q '__LIBGCC_DWARF_CIE_DATA_ALIGNMENT__' \
    && [ -x "$bin/raven-gcc-build-cc" ]; then
    printf '%s\n' "$bin"
    exit 0
fi

if [ ! -f "$tarball" ]; then
    printf 'build-gcc-build-compiler: missing source %s\n' "$tarball" >&2
    exit 1
fi

mkdir -p "$work" "$bin"
if [ ! -d "$work/src/gcc-$version" ]; then
    rm -rf "$work/src"
    mkdir -p "$work/src"
    tar xf "$tarball" -C "$work/src"
    tar xf "$work/src/$nested" -C "$work/src"
fi
if [ ! -f "$work/src/.patched" ]; then
    for patch in "$root"/tools/libc-world/patches/gcc/*.patch; do
        patch -p1 --forward -s -d "$work/src/gcc-$version" -i "$patch"
    done
    : > "$work/src/.patched"
fi

if [ ! -f "$work/deps/lib/libmpc.a" ]; then
    rm -rf "$work/depswork" "$work/deps"
    mkdir -p "$work/depswork"
    for name in gmp mpfr mpc; do
        tar xf $packages/$name/$name-*.tar.xz -C "$work/depswork"
    done
    (
        cd "$work/depswork/gmp-"* &&
            ./configure --prefix="$work/deps" --disable-shared --enable-static > "$work/gmp-configure.log" 2>&1 &&
            make -j"$jobs" > "$work/gmp-make.log" 2>&1 &&
            make install > "$work/gmp-install.log" 2>&1
    )
    (
        cd "$work/depswork/mpfr-"* &&
            ./configure --prefix="$work/deps" --with-gmp="$work/deps" --disable-shared --enable-static > "$work/mpfr-configure.log" 2>&1 &&
            make -j"$jobs" > "$work/mpfr-make.log" 2>&1 &&
            make install > "$work/mpfr-install.log" 2>&1
    )
    (
        cd "$work/depswork/mpc-"* &&
            ./configure --prefix="$work/deps" --with-gmp="$work/deps" --with-mpfr="$work/deps" --disable-shared --enable-static > "$work/mpc-configure.log" 2>&1 &&
            make -j"$jobs" > "$work/mpc-make.log" 2>&1 &&
            make install > "$work/mpc-install.log" 2>&1
    )
fi

rm -rf "$work/build" "$prefix"
mkdir -p "$work/build"
(
    cd "$work/build" &&
        "$work/src/gcc-$version/configure" \
            --prefix="$prefix" \
            --disable-bootstrap --disable-multilib --disable-shared --enable-static \
            --disable-fixincludes \
            --enable-languages=c,c++,fortran,objc \
            --with-gmp="$work/deps" --with-mpfr="$work/deps" --with-mpc="$work/deps" \
            > "$work/gcc-configure.log" 2>&1 &&
        make -j"$jobs" all-gcc all-target-libgcc > "$work/gcc-make.log" 2>&1 &&
        make install-gcc install-target-libgcc > "$work/gcc-install.log" 2>&1
)

if [ ! -x "$gcc" ]; then
    printf 'build-gcc-build-compiler: %s was not installed\n' "$gcc" >&2
    exit 1
fi

common="-D__ravenbsd__=1 -D__unix__=1 -D__unix=1 -D__ELF__=1"
uapi=
if [ -d "$packages/gcc/include" ]; then
    uapi="-isystem $packages/gcc/include"
fi
for driver in cc c++ gfortran objc; do
    case $driver in
        cc) real=$prefix/bin/gcc ;;
        c++) real=$prefix/bin/g++ ;;
        gfortran) real=$prefix/bin/gfortran ;;
        objc) real=$prefix/bin/gcc ;;
    esac
    cat > "$bin/raven-gcc-build-$driver" <<EOF
#!/bin/sh
exec $real --sysroot=$sysroot $common $uapi "\$@"
EOF
    chmod 0755 "$bin/raven-gcc-build-$driver"
done

printf '%s\n' "$bin"

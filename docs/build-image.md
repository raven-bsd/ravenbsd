<!-- SPDX-License-Identifier: BSD-3-Clause -->
# Building a Raspberry Pi 4 distribution

Use an x86-64 Linux host with rustup on `PATH`, a local filesystem supporting
symbolic links, file locks and atomic rename, and space for the Rust toolchain,
a private source tree and compilation outputs. Use a checkout path without
whitespace for the cross-build tools. On Debian/Ubuntu, install the host tools:

```sh
sudo apt-get install build-essential git curl ca-certificates patch tar xz-utils \
  python3 perl pkg-config cmake ninja-build clang llvm lld binutils \
  gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu libssl-dev zlib1g-dev \
  autoconf automake libtool gettext bison flex libblkid-dev
git clone https://github.com/raven-bsd/ravenbsd.git
cd ravenbsd
rustup show
make toolchain
rustc +ravenbsd --version
```

`rust-toolchain.toml` selects stable Rust 1.97.1 and the bare-metal targets.
`make toolchain` builds and registers the patched RavenBSD compiler and target
standard libraries from the pinned Rust distribution. This one-time host step
can be skipped if the matching `+ravenbsd` compiler with AArch64 std is already
installed. See [toolchain notes](../toolchain/README.md). Keep the toolchain
installation reachable. Python is used by existing source and fixture builders.

## Public commands

```sh
make profiles
make image PROFILE=rpi4-0.1-release JOBS=4
make verify PROFILE=rpi4-0.1-release
make image PROFILE=pi4
make image PROFILE=pi4 JOBS=4
make image PROFILE=pi4 CLEAN=1
make verify PROFILE=pi4
make clean PROFILE=pi4
```

Run the commands independently. Release operations require a clean Git tree.
`rpi4-0.1-release` selects the Pi 4 radio profile with hosted BWFM, independent
network startup, the mini UART Bluetooth overlay and the verified
[Cypress package](../proprietary/README.md) on UFS. Review its licence before
redistribution. The image includes no Wi-Fi credentials. The driver crate and
QEMU case retain their `pi4-radio` names.

`profiles/distributions.toml` maps `pi4` to AArch64, the Pi 4 firmware backend
and `pi4-rootfs`. `JOBS` bounds nested Cargo, TLS, SSH and libc-world builds.
By default the worker uses available parallelism. The frontend shows progress
and elapsed seconds; see `build/work-pi4/build.log` for the worker command and
full output. Private component logs are under `build/work-pi4/src/build/`.
The radio profile uses `build/work-rpi4-0.1-release/`. Each profile has its own lock.
A symlinked `build` directory
is rejected. Use separate real checkouts for independent builds.

`CLEAN=1` discards private profile state before rebuilding. Scoped `clean` keeps
downloaded inputs, the host compiler and published artifacts. A matching build
checks the source cache and verifies every published file again. A kernel-only
edit rebuilds the kernel with the current Git ID and reuses the SHA-256-checked
initfs and UFS from the last successful build. Shared IPC and kstat sources
also affect userspace. Cargo tracks Rust dependencies; native staging is
checked against recipe inputs and output hashes. A failed candidate never
becomes the current image.

The default image timestamp comes from the last commit affecting filesystem
inputs, so a kernel-only commit leaves filesystem bytes stable. An explicit
`SOURCE_DATE_EPOCH` takes precedence. The manifest and kernel always identify
the current clean checkout. After upgrading from a build without these cache
records, the first build populates them automatically.

### Radio release bootstrap

The Pi SD builder selects `<payload>-boot.toml` when the payload has both a
rootfs spec and that sibling profile. `rpi4-0.1-release-boot` shares the Pi
storage and console fragments with `rpi4-0.1-release`. The worker prepares
the complete release once, packs the selected programs and generated files
into the bootstrap, and installs the full release plus its overlays on UFS.
`pi4` continues to use `pi4-rootfs` for both. See the
[boot and recovery sequence](pi4-root.md#radio-release-bootstrap-and-recovery).

On a filesystem cache miss the worker checks the bootstrap destinations,
modes and SHA-256 of every staged input, including both runtime libraries,
and verifies the cached archive hash before reuse. UFS-only payload changes
can therefore reuse the archive. `initfs_epoch` in the radio manifest records
the kernel clock seed separately from the UFS `epoch`. Its default is the
last change to the bootstrap declarations, regular configuration files,
init, runtime, libc or archive builder. `SOURCE_DATE_EPOCH` sets both.

## Inputs and outputs

The initial build needs network access to the Rust registry and pinned upstream
files. Git supplies the in-tree TLS, SSH, driver glue and patches. Cargo uses
the tracked lockfiles. The disposable `build/sources` cache holds:

* Individual NetBSD driver and Raspberry Pi firmware inputs pinned by revision
  and SHA-256 in `profiles/pi4-sources.lock`. The radio release selects extra
  BWFM and hostap 2.11 files from the same NetBSD revision.
* The openrsync archive pinned in `libc/ravenlibc/world.toml`, built by
  `libc-world` with the RavenBSD platform patch.
* The pinned curl CA bundle, staged for the fetch tools and OpenSSL.

Missing files are downloaded into temporary files and hashed before insertion.
A bad cached file stops the build. Remove the named cache file to fetch it
again. No sibling repositories or old image contents are required.

Each build publishes three files for the selected profile. For `rpi4-0.1-release`:

```text
build/images/ravenbsd-rpi4-0.1-release.img
build/images/ravenbsd-rpi4-0.1-release.img.sha256
build/images/ravenbsd-rpi4-0.1-release.manifest.json
```

For `pi4`:

```text
build/images/ravenbsd-pi4.img
build/images/ravenbsd-pi4.img.sha256
build/images/ravenbsd-pi4.manifest.json
```

To [flash an existing image](pi4-sd.md), run `make flash PROFILE=rpi4-0.1-release`
or `make flash PROFILE=pi4` in a foreground terminal. Only `make flash` prompts
for a physical destination. The image build never writes to a card.

These are relative links through one atomic generation switch. Copy all three
with `cp -L` when distributing, with no build in progress. Do not edit them.
See [verification and reproducibility](release-images.md) and
[SD installation](pi4-sd.md). The internal `cargo xtask image` entry point
still supports QEMU and board fixtures; `make run ARCH=x86_64 PROFILE=base`
uses the emulated target. Fixture outputs are private test data.

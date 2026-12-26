#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""K600-122 dynamic package guest gate.

Boots the 0.1.0 UFS release/test image, stages one built/shared package group
into a copy of the writable UFS root, runs each package's documented operation
from the guest serial shell, and records argv, exit status, output and the
merged DTrace syscall records (execve, the loader openat/mmap/read and the
application's first syscalls) for every built row.

The host SSH leg is intentionally not used for the package rows: the shared
image's dynamic /bin/ssh-keygen currently page-faults during boot, so the
serial shell is the guest control path.  That fault and every application
failure stay in the serial evidence; they are not filtered out.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]
sys.path.insert(0, str(ROOT / "tests" / "dtrace"))
import trace_gate as tg  # noqa: E402  (read-only reuse of the S786/QEMU helpers)

S786 = tg.s786
SYSCALLS = tg.syscall_table()
OUT_ROOT = Path("/media/bo/Rustworx/work/k600-build/x86_64")
UFS_OFFSET = 34 * 512
UFS_SIZE = 268435456
STRIP = Path("/media/bo/Rustworx/work/k600-build/host-llvm/19.1.7/bin/llvm-strip")
# The UFS image's fail-closed `pf.conf` admits loopback only for a package
# probe, so the wget row fetches from a one-shot loopback source
# (`wget/k600-httpd.c`) that returns the guest's own /etc/passwd.
WGET_PROBE_PORT = 18081
WGET_PROBE_URL = f"http://127.0.0.1:{WGET_PROBE_PORT}/passwd"
WGET_HTTPD = "/opt/k600/bin/k600-httpd"
# The mosquitto row starts the broker on a loopback listener, publishes the
# known message with mosquitto_pub and records it with mosquitto_sub.  The
# retained flag removes the subscriber/publisher start race, and the pid file
# is the documented stop path for the daemonised broker.
MOSQUITTO_FIXTURE = "tests/fixtures/package-mosquitto/mosquitto.conf"
MOSQUITTO_CONF = "/opt/k600/bin/mosquitto/mosquitto.conf"
MOSQUITTO_HOST = "127.0.0.1"
MOSQUITTO_PORT = "18883"
MOSQUITTO_TOPIC = "k600/mosquitto"
MOSQUITTO_MESSAGE = "k600-mosquitto-ok"
MOSQUITTO_PID = "/tmp/k600-mosquitto.pid"
MOSQUITTO_OK = "/tmp/k600-mosquitto.out"
MOSQUITTO_PUB = "/opt/k600/bin/mosquitto/mosquitto_pub"
MOSQUITTO_SUB = "/opt/k600/bin/mosquitto/mosquitto_sub"
SPECIAL_BIN = {
    "libcxx": Path("/tmp/opencode/cxx-smoke"),
    "libcxxrt": Path("/tmp/opencode/cxx-smoke"),
    "libunwind": Path("/tmp/opencode/cxx-smoke"),
}
BIN_PREF = {
    "coreutils": "ls",
    "diffutils": "diff",
    "findutils": "find",
    "psmisc": "pstree",
    "procps-ng": "ps",
    "ncurses": "tput",
    "openssh": "ssh",
    "libarchive": "bsdtar",
    "libjpeg-turbo": "cjpeg",
    "pcre2": "pcre2grep",
    "e2fsprogs": "lsattr",
    "dosfstools": "mkfs.fat",
    "tcl": "tclsh8.6",
    "perl": "perl",
    "sqlite": "sqlite3",
    "file-libmagic": "file",
    "brotli": "brotli",
    "jq": "jq",
    "lua": "lua",
    "units": "units",
    "which": "which",
    "tree": "tree",
    "unzip": "unzip",
    "zip": "zip",
    "unbound": "unbound-checkconf",
    "nsd": "nsd-checkconf",
    "mosquitto": "mosquitto",
    "gzip": "gzip",
    "bzip2": "bzip2",
    "tar": "tar",
    "curl": "curl",
    "openssl": "openssl",
    "bind9": "dig",
    "binutils": "readelf",
    "libdeflate": "libdeflate-gzip",
    "mbedtls": "selftest",
    "mtools": "mtools",
    "libxml2": "xmllint",
    "xz-utils": "xz",
    "openldap": "ldapsearch",
    "bats-core": "bats",
    "exim": "exim",
    "fossil": "fossil",
    "iproute2": "ip",
    "mandoc": "mandoc",
    "openrsync": "openrsync",
    "postfix": "postfix",
    "redis": "redis-server",
    "wireguard-tools": "wg",
}
# The 0.1.0 UFS image carries only the loader and libc.so.1.  Every other
# DT_NEEDED name (including the compat sonames the packages link against and
# the C++ runtime's libgcc_s.so.1) must be staged from the built row or from
# the sysroot; treating them as base-provided made the loader look in /lib for
# a file that was never put there.
BASE_LIBS = {
    "libc.so.1",
    "ld-elf.so.1",
}

# The UFS image's POSIX shell.  It has no /bin/sh link, so a row script with a
# `#!/bin/sh` shebang has to name the shell the image actually carries.
BASE_SHELL = "/bin/brush"

# The installed app binary, or the build-tree binary when the row has no install
# step.  These are the rows whose package installs only a build-tree artifact.
BUILD_BIN = {
    "bzip2": "src/bzip2",
    "dnsmasq": "src/src/dnsmasq",
    "haproxy": "src/haproxy",
    "ksh": "src/arch/ravenbsd.i386-64/bin/ksh",
    "lz4": "src/programs/lz4",
    "nginx": "src/objs/nginx",
    "onetrue-awk": "src/a.out",
    "parallel": "src/src/parallel",
    "pigz": "src/pigz",
    "rustc-cargo": "src/build/x86_64-unknown-linux-gnu/stage2/bin/rustc",
    "toybox": "src/toybox",
    "tree": "src/tree",
    "unzip": "src/unzip",
    "zstd": "src/programs/zstd",
    "exim": "src/build-Linux-x86_64/exim",
    "fossil": "src/fossil",
    "iproute2": "src/ip/ip",
    "mandoc": "src/mandoc",
    "openrsync": "src/openrsync",
    "postfix": "src/bin/postfix",
    "redis": "src/src/redis-server",
    "wireguard-tools": "src/src/wg",
    "zip": "src/unix/zip",
}

# Row configuration files staged next to the package binary.  The nginx row
# needs a real config so `-t` exercises the parser, the pid/lock files, the
# temp paths and the listening socket, not just the usage banner.
NGINX_FIXTURE = "tests/fixtures/package-nginx/nginx.conf"
NGINX_CONF = "/opt/k600/bin/nginx/nginx.conf"
# The unbound row runs the package's own config checker against a minimal
# configuration: it parses server options, validates the chroot/directory/
# pidfile paths and resolves the run-as user, without starting a listener.
UNBOUND_FIXTURE = "tests/fixtures/package-unbound/unbound.conf"
UNBOUND_CONF = "/opt/k600/bin/unbound/unbound.conf"
# The nsd row runs the package's own config checker against a minimal
# configuration: it parses the server options and validates the paths and
# port without starting a daemon or opening a listener.
NSD_FIXTURE = "tests/fixtures/package-nsd/nsd.conf"
NSD_CONF = "/opt/k600/bin/nsd/nsd.conf"
# The libpng row runs the package's own upstream self-test: pngtest decodes
# `pngtest.png`, encodes it again and compares the result, which is the
# documented libpng round trip.  `libpng16-config --cflags` only prints compiler
# flags and never loads the library.  The runner is compiled from the package
# source against the built libpng16.a and libz.a, so the guest payload is the
# runner plus the known image, with libc.so.1 as the only DT_NEEDED library.
LIBPNG_PNG = "/opt/k600/bin/libpng/pngtest.png"
LIBPNG_OUTPUT = "/tmp/k600-pngout.png"
# The libjpeg-turbo row compresses the known PPM with cjpeg, re-encodes the
# JPEG with jpegtran without changing a DCT coefficient, and decodes both
# JPEGs back to PPM with djpeg.  A lossless transcode must produce identical
# decoded pixels, so the staged comparator accepts only byte-identical PPMs.
LIBJPEG_PPM = "/opt/k600/bin/libjpeg-turbo/k600.ppm"
LIBJPEG_JPEG = "/tmp/k600.jpg"
LIBJPEG_TRANSFORMED = "/tmp/k600-t.jpg"
LIBJPEG_DECODED = "/tmp/k600-a.ppm"
LIBJPEG_TRANSFORMED_DECODED = "/tmp/k600-b.ppm"
LIBJPEG_COMPARE = "/opt/k600/bin/k600-ppmcmp"
LIBJPEG_FIXTURE = "tests/fixtures/package-libjpeg-turbo/k600.ppm"
LIBJPEG_COMPARE_SOURCE = "tests/libc/package-lanes/steve/libjpeg-turbo/k600-ppmcmp.c"
# Rows whose documented operation needs more than the main binary.  The
# mosquitto probe starts the broker and drives it with both clients, so all
# three executables and their shared libraries are staged together.
ROW_TOOLS = {
    "mosquitto": ("mosquitto_pub", "mosquitto_sub"),
    "libjpeg-turbo": ("djpeg", "jpegtran"),
}
ROW_CONFIGS = {
    "nginx": (NGINX_FIXTURE, NGINX_CONF),
    "unbound": (UNBOUND_FIXTURE, UNBOUND_CONF),
    "nsd": (NSD_FIXTURE, NSD_CONF),
    "mosquitto": (MOSQUITTO_FIXTURE, MOSQUITTO_CONF),
    "libjpeg-turbo": (LIBJPEG_FIXTURE, LIBJPEG_PPM),
}

# A real, documented operation for the common rows.  The default is `--help`,
# which is a real output operation, never a bare `--version`.
COMMANDS = {
    "bash": "{bin} -c 'echo k600-bash-ok'",
    "dash": "{bin} -c 'echo k600-dash-ok'",
    "zsh": "{bin} -c 'echo k600-zsh-ok'",
    "mksh": "{bin} -c 'echo k600-mksh-ok'",
    "ksh": "{bin} -c 'echo k600-ksh-ok'",
    "coreutils": "{bin} --help",
    "grep": "{bin} -E root /etc/passwd",
    "sed": "{bin} -n 1p /etc/passwd",
    "gawk": "{bin} 'BEGIN { print 6 * 7 }'",
    "mawk": "{bin} 'BEGIN { print 42; printf \"%d %f\\n\", 42, 42.0 }'",
    "gzip": "{bin} -c /etc/passwd > /tmp/k600.gz; {bin} -dc /tmp/k600.gz",
    "bzip2": "{bin} -c /etc/passwd > /tmp/k600.bz2; {bin} -dc /tmp/k600.bz2",
    "xz-utils": "{bin} --version",
    "zstd": "{bin} -c /etc/passwd > /tmp/k600.zst; {bin} -dc /tmp/k600.zst",
    "lz4": "{bin} -h",
    "lzip": "{bin} -h",
    "tar": "{bin} -cf /tmp/k600.tar /etc/passwd; {bin} -tf /tmp/k600.tar",
    "cpio": "{bin} --help",
    "curl": "{bin} file:///etc/passwd",
    # GNU wget has no `file:` scheme (src/url.c supported_schemes: http, https,
    # ftp, ftps only), so the real fetch is an HTTP GET of the guest's own
    # /etc/passwd from the one-shot loopback source.
    "wget": (
        f"{WGET_HTTPD} {WGET_PROBE_PORT} /etc/passwd; "
        "{bin} -t 1 -O - " + WGET_PROBE_URL
    ),
    "openssl": "{bin} dgst -sha256 /etc/passwd",
    "sqlite": "{bin} :memory: 'select 1;'",
    "jq": "{bin} -n '1+1'",
    "lua": "{bin} -e 'print(\"k600-lua-ok\")'",
    "perl": "{bin} -e 'use 5.006; print 1'",
    "tcl": "echo 'puts [expr {6*7}]' > /tmp/k600.tcl; {bin} /tmp/k600.tcl",
    "cmake": "{bin} -E echo k600-cmake-ok",
    "ninja": "{bin} -t list",
    "make": "echo 'all:; echo k600-make-ok' > /tmp/k600.mk; {bin} -f /tmp/k600.mk",
    "rustc-cargo": "{bin} --print target-list",
    # readelf parses a known guest ELF (the base libc) and prints its header;
    # the default `addr2line --help` is usage text, not a toolchain operation.
    "binutils": "{bin} -h /usr/lib/libc.so.1",
    "ruby": "{bin} --disable-gems -e 'puts 1 + 1'",
    "m4": "echo 'define(x,ok)x' > /tmp/k600.m4; {bin} /tmp/k600.m4",
    "patch": "{bin} --help",
    "diffutils": "{bin} /etc/passwd /etc/passwd",
    "findutils": "{bin} /etc -maxdepth 1 -name passwd",
    "file-libmagic": "{bin} /etc/passwd",
    "which": "{bin} ls",
    "tree": "{bin} -L 1 /etc",
    "units": "{bin} m ft",
    "zip": "{bin} -h",
    "unzip": "{bin} -h",
    "pkgconf": "{bin} --list-all",
    "parallel": "{bin} echo ::: a b",
    "bison": "{bin} --help",
    "flex": "{bin} --help",
    "autoconf": "{bin} --help",
    "automake": "{bin} --help",
    "libtool": "{bin} --help",
    "openssh": "{bin} -G localhost",
    "rsync": "echo hi > /tmp/k600-src; {bin} /tmp/k600-src /tmp/k600-dst",
    "ncurses": "{bin} -V",
    "memcached": "{bin} -h",
    "socat": "echo hi > /tmp/k600-s; {bin} -u FILE:/tmp/k600-s CREATE:/tmp/k600-d; echo P=$?; cat /tmp/k600-d",
    "netcat-openbsd": "{bin} -h",
    "vim": "{bin} -h",
    "nano": "{bin} --help",
    "tmux": "{bin} -V",
    "screen": "{bin} -h",
    "less": "{bin} -F /etc/passwd > /tmp/k600.less",
    "htop": "{bin} --help",
    "psmisc": "{bin} --version",
    "procps-ng": "{bin} -e -o pid,comm",
    "dosfstools": "{bin} --help",
    "e2fsprogs": "{bin} /etc/passwd",
    "ethtool": "{bin} --help",
    "chrony": "{bin} --help",
    "openntpd": "{bin} -V",
    "opensmtpd": "{bin} -n",
    "mosquitto": (
        # Broker on the staged loopback config, a bounded publish retry until
        # the listener accepts, the retained known message, a one-shot
        # subscriber that records it, then the pid-file stop.  The final test
        # makes the row status mean "message received", not merely "commands
        # ran".  The guest shell returns an empty value for an external command
        # substitution (`A=$(cat file)` yields an empty A), so the pid and the
        # message are read with the POSIX `read` builtin instead.
        f"{{bin}} -c {MOSQUITTO_CONF} -d; "
        "i=0; while [ $i -lt 3 ]; do "
        f"LD_LIBRARY_PATH=/lib {MOSQUITTO_PUB} -k 5 -h {MOSQUITTO_HOST} -p {MOSQUITTO_PORT} "
        f"-t {MOSQUITTO_TOPIC} -m probe && break; "
        "i=$((i+1)); /bin/sleep 1; done; "
        f"LD_LIBRARY_PATH=/lib {MOSQUITTO_PUB} -r -k 5 -h {MOSQUITTO_HOST} -p {MOSQUITTO_PORT} "
        f"-t {MOSQUITTO_TOPIC} -m {MOSQUITTO_MESSAGE}; "
        f"LD_LIBRARY_PATH=/lib {MOSQUITTO_SUB} -C 1 -W 10 -k 5 -h {MOSQUITTO_HOST} -p {MOSQUITTO_PORT} "
        f"-t {MOSQUITTO_TOPIC} > {MOSQUITTO_OK}; S=$?; "
        f"read PID < {MOSQUITTO_PID}; kill $PID 2>/dev/null; /bin/sleep 1; "
        f"cat {MOSQUITTO_OK}; "
        f"read MSG < {MOSQUITTO_OK}; "
        f'[ $S -eq 0 ] && [ "$MSG" = {MOSQUITTO_MESSAGE} ]'
    ),
    "tinyproxy": "{bin} -h",
    "unbound": f"{{bin}} {UNBOUND_CONF}",
    "nsd": f"{{bin}} -v {NSD_CONF}",
    "haproxy": "{bin} -v",
    "dnsmasq": "{bin} --test --conf-file=/dev/null",
    # The tcpdump row enumerates the packet devices libpcap can open
    # (`tcpdump -D`, pcap_findalldevs -> getifaddrs) instead of printing the
    # usage banner; the interface list is the package's real packet-device
    # probe and needs no capture privilege.
    "tcpdump": "{bin} -D",
    "bind9": "{bin} -h",
    "nginx": f"{{bin}} -e stderr -v; {{bin}} -e stderr -t -c {NGINX_CONF}",
    "ldns": "{bin} --help",
    "pcre2": "{bin} --help",
    "libarchive": "{bin} --help",
    "brotli": "{bin} --help",
    "libdeflate": "{bin} -V",
    "c-ares": "{bin} -h",
    "libxml2": "{bin} --version",
    "luajit": "{bin} -e 'print(\"k600-luajit-ok\")'",
    "onetrue-awk": "{bin} 'BEGIN { print \"k600-awk-ok\" }'",
    "opendoas": "{bin} -L",
    "openldap": "{bin} -x -H ldap://127.0.0.1:1 -b '' -s base < /dev/null",
    "ripgrep": "{bin} root /etc/passwd",
    "bat": "{bin} --paging=never --color=never --style=plain --number /etc/passwd",
    "toybox": "{bin} --help",
    "mbedtls": "{bin}",
    "mtools": "{bin} -V",
    "bats-core": "{bin} --help",
    "exim": "{bin} -bV",
    "fossil": "{bin} help",
    "iproute2": "{bin} -h",
    "libpng": f"{{bin}} -v {LIBPNG_PNG} {LIBPNG_OUTPUT}",
    "libjpeg-turbo": (
        f"rm -f {LIBJPEG_JPEG} {LIBJPEG_TRANSFORMED} {LIBJPEG_DECODED} "
        f"{LIBJPEG_TRANSFORMED_DECODED}; "
        f"{{bin}} -quality 90 -sample 1x1 -outfile {LIBJPEG_JPEG} {LIBJPEG_PPM} "
        f"&& /opt/k600/bin/libjpeg-turbo/jpegtran -copy none -optimize "
        f"-outfile {LIBJPEG_TRANSFORMED} {LIBJPEG_JPEG} "
        f"&& /opt/k600/bin/libjpeg-turbo/djpeg -ppm -outfile {LIBJPEG_DECODED} "
        f"{LIBJPEG_JPEG} "
        f"&& /opt/k600/bin/libjpeg-turbo/djpeg -ppm "
        f"-outfile {LIBJPEG_TRANSFORMED_DECODED} {LIBJPEG_TRANSFORMED} "
        f"&& {LIBJPEG_COMPARE} {LIBJPEG_DECODED} {LIBJPEG_TRANSFORMED_DECODED}"
    ),
    "mandoc": "{bin} -h",
    "openrsync": "echo hi > /tmp/k600-src; {bin} /tmp/k600-src /tmp/k600-dst",
    "postfix": "{bin} -h",
    "redis": "{bin} --test-memory 1",
    "wireguard-tools": "{bin} --help",
    "fd": "{bin} -1 passwd /etc",
    "libvterm": "{bin} -h",
}


class GuestFailure(Exception):
    """One guest stage failed; the caller records it and continues."""

    def __init__(self, stage: str, detail: str):
        super().__init__(f"{stage}: {detail}")
        self.stage = stage
        self.detail = detail


class SerialLite:
    """QEMU stdio serial driver without the S786 violation filter.

    The S786 filter treats the base image's dynamic ssh-keygen page fault as a
    forbidden line.  This gate records that fault and keeps the serial shell
    available for the package probes; it does not suppress the bytes.
    """

    def __init__(self, process: subprocess.Popen, total_timeout: int):
        self.process = process
        self.raw = bytearray()
        self.text = ""
        self.deadline = time.monotonic() + total_timeout

    def drain(self) -> None:
        while True:
            import select

            ready, _, _ = select.select([self.process.stdout], [], [], 0.05)
            if not ready:
                return
            chunk = os.read(self.process.stdout.fileno(), 8192)
            if not chunk:
                return
            self.raw.extend(chunk)
            self.text = S786.strip_ansi(bytes(self.raw))

    def expect(self, pattern: str, timeout: int, stage: str) -> str:
        return self.expect_after(0, pattern, timeout, stage)

    def expect_after(self, start: int, pattern: str, timeout: int, stage: str) -> int:
        """Wait for `pattern` at or after `start`; return the match end offset.

        The guest shell echoes the typed command, and a wrapped echo can end a
        line with the command's own marker.  Searching from a captured offset
        (the previous row's last output, or the real status line) keeps a match
        on the echoed command from ending a row too early.
        """
        regex = re.compile(pattern, re.MULTILINE)
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            match = regex.search(self.text, start)
            if match is not None:
                return match.end()
            if time.monotonic() > self.deadline:
                raise GuestFailure(stage, "gate total timeout expired")
            self.drain()
            match = regex.search(self.text, start)
            if match is not None:
                return match.end()
            if self.process.poll() is not None:
                raise GuestFailure(
                    stage,
                    f"QEMU exited with {self.process.returncode} before `{pattern}`",
                )
        raise GuestFailure(stage, f"timeout {timeout}s waiting for `{pattern}`")

    def send(self, line: str) -> None:
        self.send_raw((line + "\n").encode())

    def send_raw(self, data: bytes) -> None:
        if self.process.poll() is not None:
            raise GuestFailure(
                "session", f"QEMU exited with {self.process.returncode}"
            )
        try:
            self.process.stdin.write(data)
            self.process.stdin.flush()
        except (BrokenPipeError, OSError) as error:
            raise GuestFailure("session", f"QEMU stdin closed: {error}") from error


def qemu_start(esp: Path, disk: Path, accel: str, smp: int, out: Path, total: int):
    vars_path = out / "ovmf-vars.fd"
    shutil.copyfile(S786.OVMF_VARS, vars_path)
    port = S786.pick_host_port()
    argv = S786.qemu_args(
        "x86_64",
        accel,
        smp,
        str(esp),
        str(disk),
        str(vars_path),
        str(S786.OVMF_CODE),
        "none",
        port,
    )
    process = subprocess.Popen(
        argv,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        bufsize=0,
    )
    return process, SerialLite(process, total), vars_path


def boot_to_shell(serial: SerialLite, timeout: int = 240) -> None:
    serial.expect(r"^RavenBSD kernel 0\.1 \(x86_64\)", timeout, "boot")
    serial.expect(r"^svcd: root pivoted to UFS at /$", 180, "boot")
    serial.expect(S786.LOGIN_PROMPT, 180, "login")
    serial.send("root")
    serial.expect(S786.PASSWORD_PROMPT, 30, "login")
    serial.send(S786.SSH_PASSWORD)
    serial.expect(S786.SHELL_PROMPT, 120, "session")
    serial.send("echo K600-SESSION-OK")
    serial.expect(r"(?m)^K600-SESSION-OK$", 30, "session")
    # The kernel gives every child a snapshot of the scheme names that are
    # registered when it is spawned (`Namespace::child_snapshot`).  The UFS
    # profile starts netd after getty, so the first login shell's snapshot has
    # no `net` and any `net:` open is denied until getty is spawned again.
    # Wait for the network service to report ready, then log in again; getty
    # restarts on shell exit, so the second shell carries the complete set.
    serial.expect(r"(?m)^netd: ready$", 180, "boot")
    start = len(serial.text)
    serial.send("exit")
    end = serial.expect_after(start, S786.LOGIN_PROMPT, 60, "login")
    serial.send("root")
    end = serial.expect_after(end, S786.PASSWORD_PROMPT, 30, "login")
    serial.send(S786.SSH_PASSWORD)
    end = serial.expect_after(end, S786.SHELL_PROMPT, 120, "session")
    serial.send("echo K600-SESSION-OK")
    serial.expect_after(end, r"(?m)^K600-SESSION-OK$", 30, "session")


def guest_run(serial: SerialLite, command: str, marker: str, timeout: int, stage: str) -> str:
    """Run one command and return only its own serial segment.

    The command prints `K600-STATUS=<n>` after the application exits and the
    unique marker after the trace drains.  Waiting for the digit-bearing status
    line first (the echoed command only carries the literal `$?`) prevents a
    wrapped echo of the application command from ending the row before it runs.
    """
    start = len(serial.text)
    serial.send(command)
    status_end = serial.expect_after(start, r"K600-STATUS=\d+", timeout, stage)
    marker_end = serial.expect_after(
        status_end, rf"(?m)^{re.escape(marker)}$", timeout, stage
    )
    return serial.text[start:marker_end]


def shell_is_back(serial: SerialLite, start: int, timeout: int, stage: str) -> bool:
    """True when a prompt appears after `start`, not one left in the scrollback.

    `expect` searches the whole accumulated serial text from offset zero, so an
    earlier prompt from the same batch would make a hung foreground process
    look recovered and the remaining rows would be typed into that process.
    """
    try:
        serial.expect_after(start, S786.SHELL_PROMPT, timeout, stage)
        return True
    except GuestFailure:
        return False


def binary_command(argv: str, target: str) -> str:
    """Attach the runtime path to the package binary, not to an earlier segment.

    A compound row such as tcl writes a script and then runs it; a prefix on
    the whole string would set the variable for the `echo` only.  Replacing
    `{bin}` keeps the environment on the actual invocation.
    """
    env = "LD_LIBRARY_PATH=/lib"
    if "{bin}" in argv:
        return argv.replace("{bin}", f"{env} {target}")
    return f"{env} {argv}"


def row_command(argv: str, marker: str) -> str:
    """Build one guest row command."""
    return (
        "/bin/dtrace -c; /bin/dtrace -e 1; /bin/dtrace -e 2; "
        f"{argv}; echo K600-STATUS=$?; "
        "/bin/dtrace -d 1; /bin/dtrace -d 2; "
        "/bin/dtrace -r 8192; /bin/dtrace -r 128; "
        f"echo {marker}"
    )


def loader_cause(segment: str) -> str | None:
    """Return the last loader diagnostic in a row segment, if any."""
    lines = [
        line.strip()
        for line in segment.splitlines()
        if line.strip().startswith("ld-elf.so.1:")
    ]
    return lines[-1] if lines else None


def shutdown(process: subprocess.Popen, serial: SerialLite) -> None:
    try:
        serial.send("/sbin/poweroff")
        serial.expect(r"(?m)^power: poweroff$", 120, "shutdown")
        process.wait(timeout=60)
    except Exception:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)


def is_elf(path: Path) -> bool:
    try:
        with path.open("rb") as handle:
            return handle.read(4) == b"\x7fELF"
    except OSError:
        return False


def is_script(path: Path) -> bool:
    try:
        with path.open("rb") as handle:
            return handle.read(2) == b"#!"
    except OSError:
        return False


def script_interp(path: Path) -> str | None:
    """Return the shebang interpreter path of a script, if it has one."""
    try:
        first = path.read_bytes().split(b"\n", 1)[0].decode("utf-8", "replace")
    except OSError:
        return None
    match = re.match(r"#!\s*(\S+)", first)
    return match.group(1) if match else None


def script_program(path: Path) -> str | None:
    """Return the program named after a `#!/usr/bin/env` shebang."""
    try:
        first = path.read_bytes().split(b"\n", 1)[0].decode("utf-8", "replace")
    except OSError:
        return None
    parts = first.split()
    if len(parts) >= 2 and parts[0].endswith("/env") and parts[0].startswith("#!"):
        return parts[1]
    return None


def exec_files(folder: Path) -> list[Path]:
    if not folder.is_dir():
        return []
    return sorted(
        path
        for path in folder.iterdir()
        if path.is_file() and os.access(path, os.X_OK) and is_elf(path)
    )


def find_binary(name: str) -> Path | None:
    special = SPECIAL_BIN.get(name)
    if special is not None and special.is_file():
        return special
    dest = OUT_ROOT / name / "dest"
    preferred = BIN_PREF.get(name)
    # A package that installs a broker in sbin and clients in bin must run the
    # named tool, so resolve the configured/canonical name in every directory
    # before falling back to the first executable of the first directory.
    for sub in ("usr/bin", "usr/sbin", "bin", "sbin"):
        if preferred:
            chosen = dest / sub / preferred
            if chosen.is_file():
                return chosen
        direct = dest / sub / name
        if direct.is_file():
            return direct
    for sub in ("usr/bin", "usr/sbin", "bin", "sbin"):
        files = exec_files(dest / sub)
        if files:
            return files[0]
    build = BUILD_BIN.get(name)
    if build:
        candidate = OUT_ROOT / name / build
        if candidate.is_file():
            return candidate
    # Last-resort lookup inside the kept build tree for a row without an install.
    for base in (OUT_ROOT / name / "src", OUT_ROOT / name / "build"):
        if not base.is_dir():
            continue
        for root, dirs, files in os.walk(base):
            dirs[:] = [
                d
                for d in dirs
                if d not in {".git", "target", "tests"}
                and not (Path(root).name == "arch" and d.startswith("linux."))
            ]
            if len(Path(root).relative_to(base).parts) > 4:
                dirs[:] = []
            for entry in files:
                if entry in {name, "a.out"}:
                    candidate = Path(root) / entry
                    if candidate.is_file() and (
                        is_script(candidate) or is_raven_elf(candidate)
                    ):
                        return candidate
    return None


def find_installed(name: str, tool: str) -> Path | None:
    """Return the installed `tool` of one package, wherever it installs it."""
    dest = OUT_ROOT / name / "dest"
    for sub in ("usr/bin", "usr/sbin", "bin", "sbin"):
        candidate = dest / sub / tool
        if candidate.is_file():
            return candidate
    return None


def find_shared(name: str) -> Path | None:
    for base in (OUT_ROOT / name / "dest/usr/lib", OUT_ROOT / name / "dest/lib"):
        if base.is_dir():
            for path in sorted(base.rglob("*.so*")):
                if path.is_file():
                    return path
    for base in (OUT_ROOT / name / "dest/usr/lib", OUT_ROOT / name / "dest/lib"):
        if base.is_dir():
            for path in sorted(base.rglob("lib{name}*.so*")):
                if path.is_file():
                    return path
    for base in (OUT_ROOT / name / "src", OUT_ROOT / name / "build"):
        if not base.is_dir():
            continue
        for root, dirs, files in os.walk(base):
            dirs[:] = [d for d in dirs if d not in {".git", "target", "tests"}]
            if len(Path(root).relative_to(base).parts) > 4:
                dirs[:] = []
            for entry in files:
                if entry.startswith(f"lib{name}") and ".so" in entry:
                    candidate = Path(root) / entry
                    if candidate.is_file():
                        return candidate
    return None


def raven_artifact(needed: list[str], interp: str | None) -> bool:
    """Whether a built ELF belongs to the Raven target, not the host build."""
    if "libc.so.1" in needed:
        return True
    if interp is not None:
        return interp == "/usr/libexec/ld-elf.so.1"
    return not needed


def read_interp(path: Path) -> str | None:
    try:
        output = subprocess.run(
            ["readelf", "-l", str(path)],
            check=True,
            capture_output=True,
            text=True,
            timeout=20,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        return None
    match = re.search(r"Requesting program interpreter: ([^\]]+)\]", output)
    return match.group(1) if match else None


def is_raven_elf(path: Path) -> bool:
    return is_elf(path) and raven_artifact(read_needed(path), read_interp(path))


def read_needed(path: Path) -> list[str]:
    try:
        output = subprocess.run(
            ["readelf", "-d", str(path)],
            check=True,
            capture_output=True,
            text=True,
            timeout=20,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        return []
    return [
        match.group(1)
        for match in re.finditer(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]", output)
    ]


def parse_runpaths(readelf_output: str) -> list[str]:
    """Return the absolute RPATH/RUNPATH directories of one object.

    The Raven loader searches a RUNPATH before the default directories and
    chooses the first candidate name without stat-ing it (FreeBSD
    `rtld-elf`'s `search_path`), so a library that lives only in /lib is not
    found when the object declares RUNPATH=/usr/lib.  The matrix stages the
    row's libraries into the directories the object itself declares.
    """
    dirs: list[str] = []
    for match in re.finditer(
        r"\((?:RUNPATH|RPATH)\)\s+Library (?:runpath|rpath): \[([^\]]*)\]",
        readelf_output,
    ):
        for directory in match.group(1).split(":"):
            directory = directory.strip()
            if not directory.startswith("/") or "$ORIGIN" in directory:
                continue
            if directory not in dirs:
                dirs.append(directory)
    return dirs


def read_runpaths(path: Path) -> list[str]:
    try:
        output = subprocess.run(
            ["readelf", "-d", str(path)],
            check=True,
            capture_output=True,
            text=True,
            timeout=20,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        return []
    return parse_runpaths(output)


def runtime_dirs(paths: list[Path]) -> list[str]:
    """Union the RPATH/RUNPATH directories of a binary and its libraries."""
    dirs: list[str] = []
    for path in paths:
        for directory in read_runpaths(path):
            if directory not in dirs:
                dirs.append(directory)
    return dirs


def lib_index() -> dict[str, Path]:
    index: dict[str, Path] = {}
    lib_dirs = ("dest/usr/lib", "dest/usr/lib64", "dest/lib", "dest/lib64")
    for package in OUT_ROOT.iterdir():
        if not package.is_dir():
            continue
        for base in (package / sub for sub in lib_dirs):
            if base.is_dir():
                for path in base.rglob("*.so*"):
                    if path.is_file():
                        index.setdefault(path.name, path)
        for base in (package / "src", package / "build"):
            if not base.is_dir():
                continue
            for root, dirs, files in os.walk(base):
                dirs[:] = [d for d in dirs if d not in {".git", "target", "tests"}]
                if len(Path(root).relative_to(base).parts) > 5:
                    dirs[:] = []
                for entry in files:
                    if ".so" in entry and entry.startswith("lib"):
                        index.setdefault(entry, Path(root) / entry)
    return index


def fresh_stage_dir(path: Path) -> Path:
    """Recreate the per-group staging directory so no stale row payload remains."""
    if path.exists():
        shutil.rmtree(path)
    path.mkdir(parents=True)
    return path


def stage_copy(source: Path, dest: Path, kind: str) -> None:
    dest.parent.mkdir(parents=True, exist_ok=True)
    if kind == "lib":
        subprocess.run(
            [str(STRIP), "--strip-unneeded", "-o", str(dest), str(source)],
            check=False,
            capture_output=True,
            timeout=60,
        )
        if not dest.exists():
            shutil.copyfile(source, dest)
    elif kind == "bin":
        subprocess.run(
            [str(STRIP), "--strip-all", "-o", str(dest), str(source)],
            check=False,
            capture_output=True,
            timeout=60,
        )
        if not dest.exists():
            shutil.copyfile(source, dest)
    else:
        shutil.copyfile(source, dest)
    dest.chmod(0o755)


def inject(image: Path, args: list[str]) -> None:
    tool = ROOT / "target/debug/ufs-inject"
    command = [
        str(tool),
        "--offset",
        str(UFS_OFFSET),
        "--size",
        str(UFS_SIZE),
        str(image),
        *args,
    ]
    result = subprocess.run(command, capture_output=True, text=True, timeout=120)
    if result.returncode != 0:
        raise GuestFailure("inject", (result.stderr or result.stdout).strip())


def probe_row(
    name: str, index: dict[str, Path], pngtest: Path | None = None
) -> dict:
    # libpng installs only the `libpng16-config` tool; the decode row runs the
    # pngtest compiled against the built library instead.
    binary = pngtest if name == "libpng" else find_binary(name)
    if binary is not None:
        mode = "script" if is_script(binary) else "exec"
        argv = COMMANDS.get(name, "{bin} --help")
        tools = [
            tool
            for tool in (
                find_installed(name, entry) for entry in ROW_TOOLS.get(name, ())
            )
            if tool is not None
        ]
        libs, missing = collect_libs(binary, index)
        for tool in tools:
            tool_libs, tool_missing = collect_libs(tool, index)
            libs.extend(tool_libs)
            missing.extend(tool_missing)
        libs = list({lib.name: lib for lib in libs}.values())
        payload = (
            binary.stat().st_size
            + sum(tool.stat().st_size for tool in tools)
            + sum(lib.stat().st_size for lib in libs)
        )
        return {
            "name": name,
            "mode": mode,
            "binary": binary,
            "tools": tools,
            "argv": argv,
            "libs": libs,
            "missing_libs": sorted(set(missing)),
            "payload_bytes": payload,
        }
    shared = find_shared(name)
    if shared is not None:
        libs, missing = collect_libs(shared, index)
        payload = shared.stat().st_size + sum(lib.stat().st_size for lib in libs)
        return {
            "name": name,
            "mode": "dlopen",
            "binary": None,
            "argv": f"/opt/k600/bin/k600-dlopen /lib/{shared.name}",
            "libs": libs,
            "missing_libs": sorted(set(missing)),
            "payload_bytes": payload,
            "shared": shared,
        }
    return {
        "name": name,
        "mode": "none",
        "binary": None,
        "argv": None,
        "libs": [],
        "missing_libs": [],
        "payload_bytes": 0,
    }


def collect_libs(binary: Path, index: dict[str, Path]) -> tuple[list[Path], list[str]]:
    found: dict[str, Path] = {}
    missing: list[str] = []
    pending = [binary]
    while pending:
        current = pending.pop()
        for soname in read_needed(current):
            if soname in BASE_LIBS or soname in found:
                continue
            source = index.get(soname)
            if source is None:
                if soname not in missing:
                    missing.append(soname)
                continue
            found[soname] = source
            pending.append(source)
    return list(found.values()), missing


def build_dlopen(out: Path) -> Path:
    source = out / "k600-dlopen.c"
    binary = out / "k600-dlopen"
    source.write_text(
        "#include <dlfcn.h>\n#include <stdio.h>\n"
        "int main(int argc, char **argv) {\n"
        "  if (argc < 2) return 2;\n"
        "  void *h = dlopen(argv[1], RTLD_NOW);\n"
        "  if (!h) { puts(dlerror()); return 1; }\n"
        "  puts(\"k600-dlopen-ok\");\n"
        "  return 0;\n"
        "}\n",
        encoding="utf-8",
    )
    wrapper = OUT_ROOT / "bin/raven-cc"
    result = subprocess.run(
        [str(wrapper), "-fPIC", str(source), "-o", str(binary), "-ldl"],
        capture_output=True,
        text=True,
        timeout=120,
    )
    if result.returncode != 0:
        raise GuestFailure("dlopen-build", (result.stderr or result.stdout)[-2000:])
    return binary


def build_http_server(out: Path) -> Path:
    """Compile the one-shot loopback HTTP source for the wget row."""
    source = ROOT / "tests/libc/package-lanes/steve/wget/k600-httpd.c"
    binary = out / "k600-httpd"
    wrapper = OUT_ROOT / "bin/raven-cc"
    result = subprocess.run(
        [str(wrapper), "-O2", str(source), "-o", str(binary)],
        capture_output=True,
        text=True,
        timeout=120,
    )
    if result.returncode != 0:
        raise GuestFailure("httpd-build", (result.stderr or result.stdout)[-2000:])
    return binary


def build_ppm_compare(out: Path) -> Path:
    """Compile the lane PPM comparator against the base libc only.

    The libjpeg-turbo row's acceptance is a byte-for-byte comparison of the
    pixel payloads decoded from the original and the losslessly transcoded
    JPEG; the helper has no libjpeg dependency.
    """
    source = ROOT / LIBJPEG_COMPARE_SOURCE
    if not source.is_file():
        raise GuestFailure("ppmcmp-build", f"missing {source}")
    binary = out / "k600-ppmcmp"
    wrapper = OUT_ROOT / "bin/raven-cc"
    result = subprocess.run(
        [str(wrapper), "-O2", str(source), "-o", str(binary)],
        capture_output=True,
        text=True,
        timeout=120,
    )
    if result.returncode != 0:
        raise GuestFailure("ppmcmp-build", (result.stderr or result.stdout)[-2000:])
    return binary


def build_pngtest(out: Path) -> tuple[Path, Path]:
    """Compile the package's upstream pngtest against the built libpng16.

    The row acceptance is a real decode/round trip, so the probe is the
    package's own `pngtest` and its known image.  The link is static against the
    built `libpng16.a` and zlib's `libz.a`; the guest therefore needs only the
    base `libc.so.1`, and no host libpng can be picked up.
    """
    source = OUT_ROOT / "libpng/src/pngtest.c"
    image = OUT_ROOT / "libpng/src/pngtest.png"
    include = OUT_ROOT / "libpng/dest/usr/include"
    library = OUT_ROOT / "libpng/dest/usr/lib/libpng16.a"
    zlib_include = OUT_ROOT / "zlib/dest/usr/include"
    zlib_library = OUT_ROOT / "zlib/dest/usr/lib/libz.a"
    for path in (source, image, include, library, zlib_include, zlib_library):
        if not path.exists():
            raise GuestFailure("pngtest-build", f"missing {path}")
    binary = out / "pngtest"
    wrapper = OUT_ROOT / "bin/raven-cc"
    result = subprocess.run(
        [
            str(wrapper),
            "-O2",
            "-I",
            str(include),
            "-I",
            str(zlib_include),
            str(source),
            str(library),
            str(zlib_library),
            "-o",
            str(binary),
        ],
        capture_output=True,
        text=True,
        timeout=120,
    )
    if result.returncode != 0:
        raise GuestFailure("pngtest-build", (result.stderr or result.stdout)[-2000:])
    return binary, image


def stage_group(
    out: Path,
    group_index: int,
    base_disk: Path,
    rows: list[dict],
    index: dict[str, Path],
    dlopen: Path,
    httpd: Path,
    ppmcmp: Path,
    pngtest_png: Path | None,
) -> tuple[Path, dict[str, list[str]]]:
    image = out / f"root-group-{group_index}.img"
    shutil.copyfile(base_disk, image)
    inject(image, ["mkdir", "/opt/k600/bin", "--parents"])
    # The UFS payload does not carry the dynamic loader in /libexec; the
    # bootstrap initfs carries it. Stage the shared runtime in the writable
    # UFS root so every injected dynamic app can exec.  The loader resolves a
    # DT_NEEDED name against /lib first and only accepts that candidate, so the
    # package libraries are staged into /lib as well; the row's own copy stays
    # in /opt/k600/lib for the dlopen rows that address it directly.
    sysroot = ROOT / "build/x86_64/sysroot"
    inject(image, ["mkdir", "/libexec", "--parents"])
    inject(image, ["mkdir", "/lib", "--parents"])
    inject(image, ["mkdir", "/opt/k600/lib", "--parents"])
    inject(image, ["mkdir", "/usr/bin", "--parents"])
    inject(image, ["put", str(sysroot / "libexec/ld-elf.so.1"), "/usr/libexec/ld-elf.so.1", "--mode", "0755", "--parents"])
    inject(image, ["put", str(sysroot / "lib/libc.so.1"), "/usr/lib/libc.so.1", "--mode", "0755", "--parents"])
    probe_dir = out / f"stage-{group_index}"
    fresh_stage_dir(probe_dir)
    staged: dict[str, list[str]] = {}
    stage_copy(dlopen, probe_dir / "k600-dlopen", "bin")
    inject(image, ["put", str(probe_dir / "k600-dlopen"), "/opt/k600/bin/k600-dlopen", "--mode", "0755"])
    staged["k600-dlopen"] = []
    stage_copy(httpd, probe_dir / "k600-httpd", "bin")
    inject(image, ["put", str(probe_dir / "k600-httpd"), WGET_HTTPD, "--mode", "0755"])
    staged["k600-httpd"] = []
    stage_copy(ppmcmp, probe_dir / "k600-ppmcmp", "bin")
    inject(
        image,
        [
            "put",
            str(probe_dir / "k600-ppmcmp"),
            LIBJPEG_COMPARE,
            "--mode",
            "0755",
        ],
    )
    staged["k600-ppmcmp"] = []
    for row in rows:
        name = row["name"]
        if row["mode"] == "none":
            continue
        missing: list[str] = []
        if row["mode"] == "dlopen":
            shared = row["shared"]
            source = shared
            dest = probe_dir / f"{name}-{shared.name}"
            stage_copy(source, dest, "lib")
            libs, missing = collect_libs(shared, index)
            inject(image, ["put", str(dest), f"/lib/{shared.name}", "--mode", "0755", "--parents"])
            runpath_source = [shared]
        else:
            source = row["binary"]
            dest = probe_dir / f"{name}-{source.name}"
            stage_copy(source, dest, "script" if row["mode"] == "script" else "bin")
            inject(image, ["put", str(dest), f"/opt/k600/bin/{name}/{source.name}", "--mode", "0755", "--parents"])
            row["bin_path"] = f"/opt/k600/bin/{name}/{source.name}"
            if name == "libpng":
                if pngtest_png is None:
                    raise GuestFailure(
                        "pngtest-stage", "the pngtest image was not built"
                    )
                inject(
                    image,
                    ["put", str(pngtest_png), LIBPNG_PNG, "--mode", "0644", "--parents"],
                )
            libs, missing = collect_libs(source, index)
            runpath_source = [source]
            for tool in row.get("tools", []):
                tool_dest = probe_dir / f"{name}-{tool.name}"
                stage_copy(tool, tool_dest, "bin")
                inject(image, ["put", str(tool_dest), f"/opt/k600/bin/{name}/{tool.name}", "--mode", "0755"])
                tool_libs, tool_missing = collect_libs(tool, index)
                libs.extend(tool_libs)
                missing.extend(tool_missing)
                runpath_source.append(tool)
            if row["mode"] == "script":
                interp = script_interp(source)
                row["interp"] = interp
                interpreter: Path | None = None
                interp_path = interp
                if interp is not None and interp.endswith("/env"):
                    program = script_program(source)
                    if program in {"bash", "sh"}:
                        interpreter = find_binary("bash")
                        interp_path = "/bin/bash"
                    elif program == "perl":
                        interpreter = find_binary("perl")
                        interp_path = "/usr/bin/perl"
                elif interp == "/bin/sh":
                    interp_path = BASE_SHELL
                elif interp is not None and interp.endswith("/perl"):
                    interpreter = find_binary("perl")
                    interp_path = "/usr/bin/perl"
                elif interp is not None and interp.endswith("bash"):
                    interpreter = find_binary("bash")
                    interp_path = "/bin/bash"
                if interpreter is not None and interp_path is not None:
                    interp_dest = probe_dir / f"{name}-interp-{interpreter.name}"
                    stage_copy(interpreter, interp_dest, "bin")
                    inject(
                        image,
                        [
                            "put",
                            str(interp_dest),
                            interp_path,
                            "--mode",
                            "0755",
                            "--parents",
                        ],
                    )
                    interp_libs, interp_missing = collect_libs(interpreter, index)
                    libs.extend(interp_libs)
                    missing.extend(interp_missing)
                    runpath_source.append(interpreter)
                row["interp_path"] = interp_path
        config = ROW_CONFIGS.get(name)
        if config is not None:
            fixture, guest_path = config
            inject(image, ["put", str(ROOT / fixture), guest_path, "--mode", "0644", "--parents"])
        libs = list({lib.name: lib for lib in libs}.values())
        for lib in libs:
            dest = probe_dir / f"{name}-{lib.name}"
            if dest.exists():
                continue
            stage_copy(lib, dest, "lib")
            inject(image, ["put", str(dest), f"/lib/{lib.name}", "--mode", "0755", "--parents"])
        # The loader searches a declared RPATH/RUNPATH before /lib and takes
        # the first candidate name without stat-ing it, so a copy at /lib only
        # is invisible to an object whose RUNPATH is /usr/lib.  Stage the
        # runtime into every directory the row's objects declare.
        for directory in runtime_dirs(runpath_source + libs):
            inject(image, ["mkdir", directory, "--parents"])
            inject(
                image,
                [
                    "put",
                    str(sysroot / "lib/libc.so.1"),
                    f"{directory}/libc.so.1",
                    "--mode",
                    "0755",
                ],
            )
            for lib in libs:
                inject(
                    image,
                    [
                        "put",
                        str(probe_dir / f"{name}-{lib.name}"),
                        f"{directory}/{lib.name}",
                        "--mode",
                        "0755",
                    ],
                )
        row["missing_libs"] = sorted(set(missing))
        staged[name] = sorted(set(lib.name for lib in libs))
    return image, staged


def group_rows(rows: list[dict], per_group: int, limit: int) -> list[list[dict]]:
    """Split rows into batches bounded by both payload bytes and row count."""
    groups: list[list[dict]] = []
    current: list[dict] = []
    current_size = 0
    per_group = max(1, per_group)
    for row in rows:
        size = row.get("payload_bytes")
        if size is None:
            size = 0
            if row.get("binary"):
                size += row["binary"].stat().st_size
            if row.get("shared"):
                size += row["shared"].stat().st_size
        if current and (current_size + size > limit or len(current) >= per_group):
            groups.append(current)
            current = []
            current_size = 0
        current.append(row)
        current_size += size
    if current:
        groups.append(current)
    return groups


def run_group(
    out: Path,
    group_index: int,
    esp: Path,
    image: Path,
    rows: list[dict],
    accel: str,
    smp: int,
    total: int,
    row_timeout: int,
) -> tuple[list[dict], list[dict], str | None]:
    """Run one batch in one guest.

    Returns `(results, pending, fatal)`.  A row that times out is interrupted
    with Ctrl-C and recorded; the batch continues.  If the guest itself dies
    (QEMU exit, lost prompt after the interrupt, group deadline), the rows that
    have not run are returned as `pending` so the caller can boot a fresh guest
    for them instead of losing the rest of the batch.
    """
    process, serial, vars_path = qemu_start(esp, image, accel, smp, out, total)
    results: list[dict] = []
    pending: list[dict] = list(rows)
    fatal: str | None = None
    try:
        boot_to_shell(serial)
        first = next((row for row in pending if row["mode"] != "none"), None)
        if first is not None:
            target = first.get("bin_path") or f"/lib/{first.get('shared').name if first.get('shared') else ''}"
            serial.send(f"ls -l {target} /usr/libexec/ld-elf.so.1 /usr/lib/libc.so.1; echo K600-DIAG")
            serial.expect(r"(?m)^K600-DIAG$", 60, "diagnostic")
            (out / "boot-diag.txt").write_text(serial.text[-4000:], encoding="utf-8")
        while pending:
            row = pending[0]
            name = row["name"]
            if row["mode"] == "none":
                results.append(
                    {
                        "name": name,
                        "mode": "none",
                        "status": "deferred-artifact",
                        "cause": "no executable or shared object in the install or build tree",
                    }
                )
                pending.pop(0)
                continue
            argv = row["argv"]
            if row["mode"] == "script":
                runner = row.get("interp_path") or ""
                target = f"{runner} {row.get('bin_path', '')}".strip()
                argv = binary_command(row["argv"], target)
            elif row["mode"] == "exec":
                argv = binary_command(row["argv"], row.get("bin_path", row["argv"]))
            else:
                argv = binary_command(row["argv"], "")
            marker = f"K600-DONE-{re.sub(r'[^A-Za-z0-9]', '-', name)}"
            command = row_command(argv, marker)
            segment = ""
            failure = None
            try:
                segment = guest_run(serial, command, marker, row_timeout, name)
            except GuestFailure as error:
                failure = str(error)
                # A row timeout leaves the shell mid-command.  Interrupt the
                # foreground job and wait for a fresh prompt so the rest of the
                # batch still runs.  If the shell does not come back, the guest
                # is dead: return the unrun rows to the caller.
                recovered = False
                if process.poll() is None:
                    resume_from = len(serial.text)
                    try:
                        serial.send_raw(b"\x03")
                        serial.send("")
                        recovered = shell_is_back(serial, resume_from, 15, name)
                    except GuestFailure:
                        recovered = False
                if not recovered:
                    fatal = failure
            row_dir = out / name
            row_dir.mkdir(parents=True, exist_ok=True)
            (row_dir / "serial.trace").write_text(segment, encoding="utf-8")
            statuses = re.findall(r"K600-STATUS=(\d+)", segment)
            exit_status = int(statuses[-1]) if statuses else None
            loader = []
            for line in segment.splitlines():
                match = re.search(r"syscall=(\d+)", line)
                if not match:
                    continue
                syscall_name = SYSCALLS.get(
                    int(match.group(1)), f"syscall-{match.group(1)}"
                )
                if syscall_name in {
                    "execve",
                    "openat",
                    "open",
                    "mmap",
                    "read",
                    "fstat",
                    "newfstatat",
                }:
                    loader.append(f"{syscall_name} {line}")
            (row_dir / "loader-trace.txt").write_text("\n".join(loader) + "\n", encoding="utf-8")
            dtrace = [
                line for line in segment.splitlines() if line.startswith("dtrace:")
            ]
            cause = loader_cause(segment) if exit_status != 0 else None
            record = {
                "name": name,
                "mode": row["mode"],
                "probe": row.get("bin_path") or row["argv"],
                "argv": argv,
                "exit": exit_status,
                "status": (
                    "pass"
                    if exit_status == 0 and failure is None
                    else "fail"
                    if failure is None or failure.startswith("timeout ")
                    else "gate-fail"
                ),
                "missing_libs": row.get("missing_libs", []),
                "loader_lines": len(loader),
                "trace": str((row_dir / "serial.trace").relative_to(out)),
                "loader_trace": str((row_dir / "loader-trace.txt").relative_to(out)),
                "dtrace": dtrace,
                "failure": failure,
            }
            if cause is not None:
                record["cause"] = cause
            results.append(record)
            pending.pop(0)
            if fatal is not None:
                break
    except GuestFailure as error:
        fatal = str(error)
    finally:
        if process.poll() is None:
            shutdown(process, serial)
        vars_path.unlink(missing_ok=True)
    (out / f"group-{group_index}-serial.log").write_bytes(bytes(serial.raw))
    return results, pending, fatal


def run_boot_only(args: argparse.Namespace) -> int:
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    disk = out / "boot-only-root.img"
    shutil.copyfile(args.disk, disk)
    process, serial, vars_path = qemu_start(
        Path(args.esp), disk, args.accel, args.smp, out, args.total_timeout
    )
    failure = None
    try:
        boot_to_shell(serial)
        listing = guest_run(
            serial,
            "/bin/dtrace -l; echo K600-STATUS=$?; echo K600-DONE-LIST",
            "K600-DONE-LIST",
            120,
            "dtrace-list",
        )
        (out / "boot-only-serial.log").write_bytes(bytes(serial.raw))
        print(listing[-2000:])
    except GuestFailure as error:
        failure = error
        (out / "boot-only-serial.log").write_bytes(bytes(serial.raw))
    finally:
        if failure is None:
            shutdown(process, serial)
        else:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=10)
        vars_path.unlink(missing_ok=True)
    if failure is not None:
        print(f"boot-only: FAIL {failure}", file=sys.stderr)
        return 1
    print("boot-only: PASS")
    return 0


def matrix_record(candidate: str, args: argparse.Namespace, matrix: list[dict], groups: int) -> dict:
    return {
        "ticket": "K600-122",
        "candidate": candidate,
        "accel": args.accel,
        "smp": args.smp,
        "groups": groups,
        "rows": sorted(matrix, key=lambda row: row["name"]),
        "built": len([row for row in matrix if row.get("status") == "pass"]),
        "failed": len([row for row in matrix if row.get("status") == "fail"]),
        "deferred_artifact": len(
            [row for row in matrix if row.get("status") == "deferred-artifact"]
        ),
        "gate_fail": len([row for row in matrix if row.get("status") == "gate-fail"]),
    }


def write_matrix(out: Path, record: dict) -> None:
    (out / "guest-matrix.json").write_text(
        json.dumps(record, indent=2) + "\n", encoding="utf-8"
    )


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="k600-122-dynamic-guest")
    parser.add_argument("--results", required=True)
    parser.add_argument("--esp", required=True)
    parser.add_argument("--disk", required=True)
    parser.add_argument(
        "--out",
        default=None,
        help="artifact directory; defaults to <results>/guest",
    )
    parser.add_argument("--accel", default="kvm", choices=("kvm", "tcg"))
    parser.add_argument("--smp", type=int, default=2)
    parser.add_argument(
        "--total-timeout",
        type=int,
        default=0,
        help="per-group cap; 0 derives boot + rows*row-timeout + margin",
    )
    parser.add_argument("--row-timeout", type=int, default=60)
    parser.add_argument("--rows-per-group", type=int, default=16)
    parser.add_argument("--max-group-mb", type=int, default=90)
    parser.add_argument("--only", default=None, help="comma-separated package names")
    parser.add_argument(
        "--resume",
        action="store_true",
        help="reuse pass/fail/deferred rows already in <out>/guest-matrix.json",
    )
    parser.add_argument("--boot-only", action="store_true")
    args = parser.parse_args(argv)
    if args.out is None:
        args.out = str(Path(args.results) / "guest")
    if args.boot_only:
        return run_boot_only(args)

    results_dir = Path(args.results)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    index = lib_index()
    dlopen = build_dlopen(out)
    httpd = build_http_server(out)
    ppmcmp = build_ppm_compare(out)
    built: list[str] = []
    for path in sorted(results_dir.glob("x86_64/*.json")):
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            continue
        if isinstance(data, dict) and data.get("status") == "built":
            built.append(data["name"])
    if args.only:
        wanted = {name.strip() for name in args.only.split(",") if name.strip()}
        built = [name for name in built if name in wanted]
    candidate = subprocess.run(
        ["git", "-C", str(ROOT), "rev-parse", "HEAD"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()
    done_rows: dict[str, dict] = {}
    if args.resume:
        previous = out / "guest-matrix.json"
        if previous.is_file():
            try:
                old = json.loads(previous.read_text(encoding="utf-8"))
            except (OSError, json.JSONDecodeError):
                old = {}
            for row in old.get("rows", []):
                if row.get("status") in ("pass", "fail", "deferred-artifact"):
                    done_rows[row["name"]] = row
        built = [name for name in built if name not in done_rows]
    # The pngtest runner needs the built libpng and zlib package trees, so it is
    # only compiled when the libpng row is selected.
    pngtest = pngtest_png = None
    if "libpng" in built:
        pngtest, pngtest_png = build_pngtest(out)
    rows = [probe_row(name, index, pngtest) for name in built]
    groups = group_rows(rows, args.rows_per_group, args.max_group_mb * 1024 * 1024)

    matrix: list[dict] = list(done_rows.values())
    queue: list[list[dict]] = list(groups)
    group_index = 0
    if args.resume:
        used = [
            int(path.name.split("-", 1)[1])
            for path in out.glob("group-*")
            if path.name.split("-", 1)[1].isdigit()
        ]
        group_index = max(used, default=-1) + 1
    while queue:
        group = queue.pop(0)
        group_dir = out / f"group-{group_index}"
        group_dir.mkdir(parents=True, exist_ok=True)
        # One boot plus one bounded command per row; the 240 s boot allowance
        # covers firmware, the UFS pivot and login on a cold image.
        group_timeout = args.total_timeout or (
            240 + len(group) * args.row_timeout + 120
        )
        try:
            image, staged = stage_group(
                group_dir,
                group_index,
                Path(args.disk),
                group,
                index,
                dlopen,
                httpd,
                ppmcmp,
                pngtest_png,
            )
        except GuestFailure as error:
            for row in group:
                matrix.append(
                    {
                        "name": row["name"],
                        "mode": row["mode"],
                        "status": "deferred-image",
                        "cause": str(error),
                    }
                )
            (group_dir / "stage-failure.txt").write_text(str(error) + "\n", encoding="utf-8")
            group_index += 1
            write_matrix(out, matrix_record(candidate, args, matrix, group_index))
            continue
        results, pending, fatal = run_group(
            group_dir,
            group_index,
            Path(args.esp),
            image,
            group,
            args.accel,
            args.smp,
            group_timeout,
            args.row_timeout,
        )
        matrix.extend(results)
        (group_dir / "staged.json").write_text(
            json.dumps(staged, indent=2) + "\n", encoding="utf-8"
        )
        group_index += 1
        if pending:
            if not results:
                # The guest never reached this batch.  Record the head row so
                # the queue makes progress, and retry the rest in a new guest.
                head = pending.pop(0)
                matrix.append(
                    {
                        "name": head["name"],
                        "mode": head["mode"],
                        "status": "gate-fail",
                        "cause": fatal or "guest batch never started",
                    }
                )
            if pending:
                queue.insert(0, pending)
        write_matrix(out, matrix_record(candidate, args, matrix, group_index))
    record = matrix_record(candidate, args, matrix, group_index)
    write_matrix(out, record)
    print(json.dumps(record, indent=2))
    return 0 if not any(row.get("status") == "gate-fail" for row in matrix) else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))

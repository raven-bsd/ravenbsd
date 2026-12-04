#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Pure stage parser for the x86 firmware and preloader harness.

The tracker is fed serial lines with the host monotonic timestamp at which each line was read.
It keeps the S85i stage definitions unchanged and adds the three preloader intervals the ticket
separates: QEMU process initialisation, OVMF/platform initialisation and boot selection.

All time values are host monotonic nanoseconds; the report converts them to milliseconds.
"""

import re

ANSI = re.compile(rb"\x1b\[[0-9;?=]*[A-Za-z]")
KERNEL_ID = re.compile(r"RavenBSD kernel 0\.1 \([^)]*\) ([0-9A-Za-z_.-]+)")


class StageError(Exception):
    """The serial stream cannot be turned into a complete, monotonic stage row."""


def strip_ansi(raw):
    """Return the serial line as UTF-8 text without terminal control sequences."""
    if isinstance(raw, bytes):
        return ANSI.sub(b"", raw).decode("utf-8", "replace").rstrip("\r")
    return ANSI.sub(b"", raw.encode("utf-8", "replace")).decode("utf-8", "replace").rstrip("\r")


def _ms(later, earlier):
    return (later - earlier) / 1_000_000.0


def compute_stages(start_ns, connect_ns, events, mode):
    """Return the separated stage row for one run.

    `events` is a sequence of `(host_monotonic_ns, serial_line)` pairs. `connect_ns` is the
    moment the QEMU serial socket accepted the connection; it marks the end of QEMU process
    initialisation. Every stage is taken from the first occurrence of its exact S85i marker.
    """
    if mode not in ("current", "disk-first"):
        raise StageError("unknown boot mode: %s" % mode)
    if connect_ns is None:
        raise StageError("serial socket never connected")

    first_bdsdxe = None
    loader = None
    kernel = None
    first_svcd = None
    getty = None
    login = None
    password = None
    brush = None
    kernel_id = None
    dvd_entries = set()
    disk_start = None
    started = []

    for stamp, raw in events:
        text = strip_ansi(raw)
        if text.startswith("BdsDxe:"):
            if first_bdsdxe is None:
                first_bdsdxe = stamp
            if "failed to load" in text and "DVD-ROM" in text:
                option = re.search(r"Boot([0-9A-Fa-f]{4})", text)
                dvd_entries.add(option.group(1) if option else text)
            if text.startswith('BdsDxe: starting'):
                started.append(text)
                if disk_start is None and "HARDDISK" in text:
                    disk_start = stamp
        if loader is None and "loader: RavenBSD loader 0.1 (" in text:
            loader = stamp
        match = KERNEL_ID.search(text)
        if match:
            if kernel is None:
                kernel = stamp
            if kernel_id is None or len(match.group(1)) > len(kernel_id):
                kernel_id = match.group(1)
        if first_svcd is None and "svcd:" in text:
            first_svcd = stamp
        if getty is None and "svcd: getty up" in text:
            getty = stamp
        if login is None and "login:" in text:
            login = stamp
        if password is None and re.search(r"(?i)password:", text):
            password = stamp
        if brush is None and "raven# " in text:
            brush = stamp

    missing = []
    for name, value in (
        ("boot_manager", first_bdsdxe),
        ("loader", loader),
        ("kernel", kernel),
        ("svcd", first_svcd),
        ("getty", getty),
        ("login", login),
        ("password", password),
        ("brush", brush),
    ):
        if value is None:
            missing.append(name)
    if missing:
        raise StageError("missing serial markers: %s" % ",".join(missing))

    if mode == "disk-first":
        if dvd_entries:
            raise StageError(
                "disk-first boot tried a DVD entry %d time(s)" % len(dvd_entries)
            )
        if disk_start is None:
            raise StageError("disk-first boot never started the hard disk entry")
    if loader <= first_bdsdxe:
        raise StageError("loader banner is not after boot selection")
    if kernel <= loader:
        raise StageError("kernel banner is not after the loader banner")
    if first_svcd < kernel:
        raise StageError("svcd line is before the kernel banner")
    if getty < first_svcd:
        raise StageError("getty is before the first svcd line")
    if login <= getty:
        raise StageError("login prompt is not after getty")
    if password < login:
        raise StageError("password prompt is before the login prompt")
    if brush <= login or brush <= password:
        raise StageError("brush prompt is not after login/password")
    if connect_ns <= start_ns:
        raise StageError("QEMU serial socket connected at the start timestamp")
    if first_bdsdxe < connect_ns:
        raise StageError("firmware output arrived before the serial socket connected")

    return {
        "qemu_init": _ms(connect_ns, start_ns),
        "ovmf": _ms(first_bdsdxe, connect_ns),
        "boot_select": _ms(loader, first_bdsdxe),
        "firmware": _ms(loader, start_ns),
        "loader": _ms(kernel, loader),
        "kernel": _ms(first_svcd, kernel),
        "services": _ms(getty, first_svcd),
        "getty": _ms(login, getty),
        "login_abs": _ms(login, start_ns),
        "login_to_password": _ms(password, login),
        "password": _ms(brush, password),
        "auth": _ms(brush, login),
        "total": _ms(brush, start_ns),
        "dvd_attempts": len(dvd_entries),
        "disk_first_entry": disk_start is not None,
        "boot_entries": started,
        "kernel_id": kernel_id,
    }

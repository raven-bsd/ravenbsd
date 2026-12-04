#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the x86 preloader stage parser (no QEMU)."""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import parser


def at(ms):
    return 1_000_000 * ms


def line(ms, text):
    return (at(ms), text)


def healthy_disk_first():
    return [
        line(2, ""),
        line(10, 'BdsDxe: loading Boot0001 "UEFI QEMU HARDDISK QM00001 " from PciRoot(0x0)'),
        line(11, 'BdsDxe: starting Boot0001 "UEFI QEMU HARDDISK QM00001 " from PciRoot(0x0)'),
        line(400, "loader: RavenBSD loader 0.1 (x86_64)"),
        line(500, "loader: memory map: 26 regions"),
        line(900, "RavenBSD kernel 0.1 (x86_64) e32e4d739 "),
        line(910, "svcd: bootstrap plan: logd pcid devd"),
        line(1300, "svcd: getty up"),
        line(1400, "login:"),
        line(1450, "Password:"),
        line(1500, "raven# "),
    ]


class StageTest(unittest.TestCase):
    def test_stages_are_separated(self):
        stages = parser.compute_stages(
            start_ns=0,
            connect_ns=at(5),
            events=healthy_disk_first(),
            mode="disk-first",
        )
        self.assertEqual(stages["qemu_init"], 5.0)
        self.assertEqual(stages["ovmf"], 5.0)
        self.assertEqual(stages["boot_select"], 390.0)
        self.assertEqual(stages["firmware"], 400.0)
        self.assertEqual(stages["loader"], 500.0)
        self.assertEqual(stages["kernel"], 10.0)
        self.assertEqual(stages["services"], 390.0)
        self.assertEqual(stages["getty"], 100.0)
        self.assertEqual(stages["login_abs"], 1400.0)
        self.assertEqual(stages["login_to_password"], 50.0)
        self.assertEqual(stages["password"], 50.0)
        self.assertEqual(stages["auth"], 100.0)
        self.assertEqual(stages["total"], 1500.0)

    def test_disk_first_rejects_dvd_attempt(self):
        events = healthy_disk_first()
        events.insert(
            1,
            line(
                8,
                'BdsDxe: failed to load Boot0001 "UEFI QEMU DVD-ROM QM00005 " from PciRoot(0x0): Not Found',
            ),
        )
        with self.assertRaises(parser.StageError):
            parser.compute_stages(0, at(5), events, "disk-first")

    def test_current_records_dvd_attempt(self):
        events = healthy_disk_first()
        events.insert(
            1,
            line(
                8,
                'BdsDxe: failed to load Boot0001 "UEFI QEMU DVD-ROM QM00005 " from PciRoot(0x0): Not Found',
            ),
        )
        result = parser.compute_stages(0, at(5), events, "current")
        self.assertEqual(result["dvd_attempts"], 1)
        self.assertEqual(result["disk_first_entry"], True)

    def test_fixed_timestamp_is_rejected(self):
        events = [(at(0), text) for _, text in healthy_disk_first()]
        with self.assertRaises(parser.StageError):
            parser.compute_stages(0, at(0), events, "disk-first")

    def test_boot_selection_timestamp_must_follow_firmware(self):
        events = healthy_disk_first()
        events[3] = line(10, "loader: RavenBSD loader 0.1 (x86_64)")
        with self.assertRaises(parser.StageError):
            parser.compute_stages(0, at(5), events, "disk-first")

    def test_missing_brush_is_rejected(self):
        events = [event for event in healthy_disk_first() if "raven# " not in event[1]]
        with self.assertRaises(parser.StageError):
            parser.compute_stages(0, at(5), events, "disk-first")

    def test_missing_kernel_banner_is_rejected(self):
        events = [event for event in healthy_disk_first() if "RavenBSD kernel" not in event[1]]
        with self.assertRaises(parser.StageError):
            parser.compute_stages(0, at(5), events, "disk-first")

    def test_strip_ansi(self):
        self.assertEqual(parser.strip_ansi(b"\x1b[2J\x1b[01;01Hlogin:"), "login:")

    def test_partial_kernel_line_keeps_the_full_build_id(self):
        events = healthy_disk_first()
        events.insert(5, line(899, "RavenBSD kernel 0.1 (x86_64) e"))
        stages = parser.compute_stages(0, at(5), events, "disk-first")
        self.assertEqual(stages["kernel_id"], "e32e4d739")

    def test_partial_dvd_line_is_counted_once(self):
        events = healthy_disk_first()
        prefix = 'BdsDxe: failed to load Boot0001 "UEFI QEMU DVD-ROM QM00005 "'
        events.insert(1, line(7, prefix))
        events.insert(2, line(8, prefix + " from PciRoot(0x0): Not Found"))
        stages = parser.compute_stages(0, at(5), events, "current")
        self.assertEqual(stages["dvd_attempts"], 1)


if __name__ == "__main__":
    unittest.main()

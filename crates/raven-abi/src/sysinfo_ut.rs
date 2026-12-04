// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the `SYSINFO` record layout.

use super::*;

#[test]
fn layout_is_frozen() {
    assert_eq!(core::mem::size_of::<SysInfo>(), 32);
    assert_eq!(core::mem::align_of::<SysInfo>(), 8);
    assert_eq!(core::mem::offset_of!(SysInfo, cpus_conf), 0);
    assert_eq!(core::mem::offset_of!(SysInfo, cpus_online), 4);
    assert_eq!(core::mem::offset_of!(SysInfo, mem_total_pages), 8);
    assert_eq!(core::mem::offset_of!(SysInfo, mem_free_pages), 16);
    assert_eq!(core::mem::offset_of!(SysInfo, boot_time_ns), 24);
}

#[test]
fn fields_round_trip() {
    let info = SysInfo {
        cpus_conf: 4,
        cpus_online: 3,
        mem_total_pages: 262_144,
        mem_free_pages: 131_072,
        boot_time_ns: 1_700_000_000_000_000_000,
    };
    assert_eq!(info.cpus_conf, 4);
    assert_eq!(info.cpus_online, 3);
    assert_eq!(info.mem_total_pages, 262_144);
    assert_eq!(info.mem_free_pages, 131_072);
    assert_eq!(info.boot_time_ns, 1_700_000_000_000_000_000);
}

#[test]
fn default_is_zeroed() {
    let info = SysInfo::default();
    assert_eq!(info.cpus_conf, 0);
    assert_eq!(info.cpus_online, 0);
    assert_eq!(info.mem_total_pages, 0);
    assert_eq!(info.mem_free_pages, 0);
    assert_eq!(info.boot_time_ns, 0);
}

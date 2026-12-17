// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! No firmware display is configured on the generic AArch64 platform. Keep its boot-consumer
//! self-test independent of Pi MMIO and the framebuffer-sized shadow allocation.

/// No display geometry is supplied on this platform.
pub fn columns() -> Option<u32> {
    None
}

/// Begin an update with no active display.
pub fn begin_batch() {}

/// Finish an update with no active display.
pub fn end_batch() {}

/// No scanout is owned on this platform.
pub fn write_text(_bytes: &[u8]) {}

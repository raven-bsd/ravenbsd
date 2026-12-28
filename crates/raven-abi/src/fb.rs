// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Active linear framebuffer geometry returned by `FB_INFO`.
//!
//! `FB_CONSOLE_SIZE` reports the grid selected by the kernel, including
//! physical-size and administrator preferences. Both queries are read-only.

/// BSD window size: rows, columns, usable pixel width and height.
pub type ConsoleSize = [u16; 4];

/// Linear framebuffer geometry.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FbInfo {
    /// Visible width in pixels.
    pub width: u32,
    /// Visible height in pixels.
    pub height: u32,
    /// Bytes from one scanline to the next.
    pub pitch: u32,
    /// Bits per pixel.
    pub depth: u32,
}

const _: () = assert!(core::mem::size_of::<FbInfo>() == 16);
const _: () = assert!(core::mem::align_of::<FbInfo>() == 4);
const _: () = assert!(core::mem::offset_of!(FbInfo, width) == 0);
const _: () = assert!(core::mem::offset_of!(FbInfo, height) == 4);
const _: () = assert!(core::mem::offset_of!(FbInfo, pitch) == 8);
const _: () = assert!(core::mem::offset_of!(FbInfo, depth) == 12);

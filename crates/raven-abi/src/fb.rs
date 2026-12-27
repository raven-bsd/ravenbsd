// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Active linear framebuffer geometry returned by `FB_INFO`.
//!
//! The record lets a console session size its PTY to the text grid of the display the kernel
//! actually drives. `raven_fb::present::ConsoleLayout` selects the native Terminus strike and
//! maximum whole-cell 1:1 text grid from these physical dimensions, centering only the remainder;
//! dividing the raw scanout dimensions by a fixed 8x16 cell is incorrect. It is a read-only query;
//! non-display platforms return `EOPNOTSUPP`.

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

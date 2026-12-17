// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `FB_INFO` (`0x98`): active linear framebuffer geometry for console session sizing.

use raven_abi::errno::Errno;
#[cfg(raven_pi4)]
use raven_abi::fb::FbInfo;
#[cfg(raven_pi4)]
use raven_usercopy::UserSlice;

use crate::syscall::SyscallFrame;
#[cfg(raven_pi4)]
use crate::usercopy::copy_to_user;

/// `fb_info(out: *mut FbInfo) -> 0`.
pub fn get(frame: &SyscallFrame) -> Result<usize, Errno> {
    #[cfg(not(raven_pi4))]
    {
        let _ = frame;
        Err(Errno::EOPNOTSUPP)
    }
    #[cfg(raven_pi4)]
    {
        let geometry = crate::arch::aarch64::fb::geometry().ok_or(Errno::EOPNOTSUPP)?;
        let info = FbInfo {
            width: geometry.width,
            height: geometry.height,
            pitch: geometry.pitch,
            depth: geometry.depth,
        };
        let destination = UserSlice::new(
            frame.rdi,
            u64::try_from(core::mem::size_of::<FbInfo>()).map_err(|_| Errno::EFAULT)?,
        )?;
        // SAFETY: `info` is a live stack value and the slice covers exactly its bytes.
        let bytes = unsafe {
            core::slice::from_raw_parts(
                core::ptr::addr_of!(info).cast::<u8>(),
                core::mem::size_of::<FbInfo>(),
            )
        };
        copy_to_user(destination, bytes)?;
        Ok(0)
    }
}

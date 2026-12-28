// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Read the active framebuffer geometry or the selected console window size.

use raven_abi::errno::Errno;
#[cfg(raven_pi4)]
use raven_abi::fb::FbInfo;
#[cfg(raven_pi4)]
use raven_usercopy::UserSlice;

use crate::syscall::SyscallFrame;
#[cfg(raven_pi4)]
use crate::usercopy::copy_to_user;

/// Copy a single geometry snapshot in the requested ABI format.
pub fn get(frame: &SyscallFrame) -> Result<usize, Errno> {
    #[cfg(not(raven_pi4))]
    {
        let _ = frame;
        Err(Errno::EOPNOTSUPP)
    }
    #[cfg(raven_pi4)]
    {
        let geometry = crate::arch::aarch64::fb::geometry().ok_or(Errno::EOPNOTSUPP)?;
        if frame.rax == raven_abi::syscall::FB_CONSOLE_SIZE as u64 {
            let size = geometry.winsize.map(u16::to_ne_bytes);
            let bytes = size.as_flattened();
            copy_to_user(UserSlice::new(frame.rdi, bytes.len() as u64)?, bytes)?;
            return Ok(0);
        }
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

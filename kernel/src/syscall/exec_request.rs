// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The `PROC_EXEC` wire decoder. The caller supplies the checked user-copy operation.

use raven_abi::errno::Errno;
use raven_abi::exec::EXEC_FLAG_FD_ACTIONS;

const REQUEST_BYTES: u64 = 88;
const EXTENSION_BYTES: u64 = 16;
const EXEC_FLAG_CWD: u64 = 0x1;
pub(super) const EXEC_FLAG_FILE: u64 = 0x2;
const EXEC_FLAG_SCRIPT: u64 = 0x4;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Script {
    pub(super) handle: u64,
    pub(super) prefix: u64,
    pub(super) len: u64,
}

#[derive(Debug)]
pub(super) struct Request {
    pub(super) image: u64,
    pub(super) image_len: u64,
    pub(super) path: u64,
    pub(super) path_len: u64,
    pub(super) argv: u64,
    pub(super) argc: u64,
    pub(super) envp: u64,
    pub(super) envc: u64,
    pub(super) close_list: u64,
    pub(super) close_count: u64,
    pub(super) flags: u64,
    pub(super) cwd: u64,
    pub(super) cwd_len: u64,
    pub(super) script: Option<Script>,
}

impl Request {
    pub(super) fn read(
        pointer: u64,
        mut copy: impl FnMut(u64, &mut [u8]) -> Result<(), Errno>,
    ) -> Result<Self, Errno> {
        let mut bytes = [0; REQUEST_BYTES as usize];
        copy(pointer, &mut bytes)?;
        let flags = word(&bytes, 80);

        if flags & !(EXEC_FLAG_CWD | EXEC_FLAG_FILE | EXEC_FLAG_SCRIPT | EXEC_FLAG_FD_ACTIONS) != 0
            || flags & (EXEC_FLAG_SCRIPT | EXEC_FLAG_FD_ACTIONS) != 0 && flags & EXEC_FLAG_FILE == 0
        {
            return Err(Errno::EINVAL);
        }

        let mut cwd = [0; EXTENSION_BYTES as usize];
        if flags & EXEC_FLAG_CWD != 0 {
            let address = pointer.checked_add(REQUEST_BYTES).ok_or(Errno::EFAULT)?;
            copy(address, &mut cwd)?;
        }

        let script = if flags & EXEC_FLAG_SCRIPT != 0 {
            let address = pointer
                .checked_add(REQUEST_BYTES + EXTENSION_BYTES)
                .ok_or(Errno::EFAULT)?;
            let mut trailer = [0; 24];
            copy(address, &mut trailer)?;
            Some(Script {
                handle: word(&trailer, 0),
                prefix: word(&trailer, 8),
                len: word(&trailer, 16),
            })
        } else {
            None
        };
        Ok(Self {
            image: word(&bytes, 0),
            image_len: word(&bytes, 8),
            path: word(&bytes, 16),
            path_len: word(&bytes, 24),
            argv: word(&bytes, 32),
            argc: word(&bytes, 40),
            envp: word(&bytes, 48),
            envc: word(&bytes, 56),
            close_list: word(&bytes, 64),
            close_count: word(&bytes, 72),
            flags,
            cwd: word(&cwd, 0),
            cwd_len: word(&cwd, 8),
            script,
        })
    }
}

fn word(bytes: &[u8], offset: usize) -> u64 {
    let mut value = [0; 8];
    if let Some(slice) = bytes.get(offset..offset.saturating_add(8)) {
        value.copy_from_slice(slice);
    }
    u64::from_le_bytes(value)
}

#[cfg(test)]
#[path = "exec_ut.rs"]
mod tests;

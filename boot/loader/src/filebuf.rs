// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Whole-file reads into a caller-provided page buffer.
//!
//! NetBSD `sys/lib/libsa/loadfile_elf32.c:readfile_local` reads a file section straight into the
//! destination address and treats a short read as `EIO`; this module keeps the same contract for
//! the initfs page allocation.

use alloc::format;
use alloc::string::String;

/// Fill `buffer[..length]` from `read`, reject a short read and zero the rest of the page buffer.
///
/// The caller passes the page-rounded allocation so the unused tail of the last page is cleared
/// before the pages become kernel-owned memory. A read that returns fewer bytes than the file
/// length is an error: the unread tail would otherwise be firmware memory presented as initfs.
pub fn read_exact_padded<F>(buffer: &mut [u8], length: usize, read: F) -> Result<(), String>
where
    F: FnOnce(&mut [u8]) -> Result<usize, String>,
{
    if length > buffer.len() {
        return Err(format!(
            "file length {length} exceeds the {}-byte page buffer",
            buffer.len()
        ));
    }
    let read_len = read(&mut buffer[..length])?;
    if read_len != length {
        return Err(format!("read {read_len} of {length} bytes"));
    }
    buffer[length..].fill(0);
    Ok(())
}

#[cfg(test)]
#[path = "filebuf_ut.rs"]
mod tests;

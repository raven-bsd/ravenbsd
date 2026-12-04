// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `copy_file_range` C-contract tests over the personality bounce loop.

use raven_libc_personality_linux::seams::{Errno, FileIo};
use raven_libc_personality_linux::sendfile::copy_file_range;

/// Two descriptors over one in-memory input and one output buffer.
struct Files {
    input: Vec<u8>,
    output: Vec<u8>,
}

impl FileIo for Files {
    fn read(&mut self, fd: i32, buffer: &mut [u8]) -> Result<usize, Errno> {
        if fd != 3 {
            return Err(Errno::EBADF);
        }
        let count = buffer.len().min(self.input.len());
        buffer[..count].copy_from_slice(&self.input[..count]);
        self.input.drain(..count);
        Ok(count)
    }

    fn write(&mut self, fd: i32, buffer: &[u8]) -> Result<usize, Errno> {
        if fd != 4 {
            return Err(Errno::EBADF);
        }
        self.output.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn pread(&mut self, fd: i32, buffer: &mut [u8], offset: i64) -> Result<usize, Errno> {
        if fd != 3 {
            return Err(Errno::EBADF);
        }
        let start = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
        let source = self.input.get(start..).ok_or(Errno::EINVAL)?;
        let count = buffer.len().min(source.len());
        buffer[..count].copy_from_slice(&source[..count]);
        Ok(count)
    }

    fn pwrite(&mut self, fd: i32, buffer: &[u8], _offset: i64) -> Result<usize, Errno> {
        self.write(fd, buffer)
    }
}

fn files_with(data: &[u8]) -> Files {
    Files {
        input: data.to_vec(),
        output: Vec::new(),
    }
}

#[test]
fn copy_file_range_copies_the_requested_range() {
    let mut files = files_with(b"hello");
    assert_eq!(copy_file_range(&mut files, 3, None, 4, None, 5, 0), Ok(5));
    assert_eq!(files.output, b"hello");
}

#[test]
fn copy_file_range_rejects_a_nonzero_flags_word() {
    let mut files = files_with(b"abc");
    assert_eq!(
        copy_file_range(&mut files, 3, None, 4, None, 3, 1),
        Err(Errno::EINVAL)
    );
}

#[test]
fn copy_file_range_copies_nothing_for_a_zero_length() {
    let mut files = files_with(b"abc");
    assert_eq!(copy_file_range(&mut files, 3, None, 4, None, 0, 0), Ok(0));
}

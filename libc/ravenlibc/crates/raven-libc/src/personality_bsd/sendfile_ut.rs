// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the native FreeBSD `sendfile(2)` ABI and transfer semantics.
//!
//! The ABI-shape row reads the shipped header and the two personality exports as source text,
//! the same way `archive_exports::a5_no_mangle_outside_the_shell` audits the shell. The
//! behavioural rows drive the pure bounce loop with a fake file/socket seam.

use core::ffi::c_int;
use std::fs;
use std::path::PathBuf;

use raven_libc_abi::errno::{EAGAIN, EINVAL, Errno};

use super::{BOUNCE, SendFileIo, SendFileVecs, SfHdtr, sendfile_impl};

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(relative: &str) -> String {
    let path = crate_root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// Count the top-level parameters of the first occurrence of `marker`.
fn parameter_count(source: &str, marker: &str) -> usize {
    let start = match source.find(marker) {
        Some(index) => index.saturating_add(marker.len()),
        None => panic!("{marker} is not defined"),
    };
    let mut depth = 0usize;
    let mut count = 0usize;
    let mut token = false;
    for character in source[start..].chars() {
        match character {
            '(' | '[' | '<' => {
                depth = depth.saturating_add(1);
                token = true;
            }
            ')' | ']' => {
                if depth == 0 {
                    return count.saturating_add(usize::from(token));
                }
                depth = depth.saturating_sub(1);
            }
            '>' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                count = count.saturating_add(usize::from(token));
                token = false;
            }
            character if character.is_whitespace() => {}
            _ => token = true,
        }
    }
    panic!("unterminated parameter list for {marker}");
}

#[test]
fn native_sendfile_has_the_freebsd_seven_argument_shape() {
    let header = read("../../include/sys/sendfile.h");
    assert!(
        header.contains("struct sf_hdtr {"),
        "the header must expose struct sf_hdtr"
    );
    assert!(
        header.contains("int sendfile(int, int, off_t, size_t, struct sf_hdtr *, off_t *, int);"),
        "the header must declare the FreeBSD seven-argument int sendfile"
    );
    assert!(
        !header.contains("ssize_t sendfile(int, int, off_t *, size_t);"),
        "the Linux four-argument sendfile must not be the native declaration"
    );
    assert_eq!(
        parameter_count(&header, "int sendfile("),
        7,
        "the header sendfile declaration must take seven arguments"
    );

    let bsd = read("src/personality_bsd/sendfile.rs");
    assert!(
        bsd.contains("no_mangle"),
        "the native sendfile must be the exported symbol"
    );
    assert!(
        bsd.contains("fn sendfile("),
        "the BSD personality must define the native sendfile"
    );
    assert_eq!(
        parameter_count(&bsd, "fn sendfile("),
        7,
        "the native export must take seven arguments"
    );
    assert!(
        bsd.contains("-> c_int"),
        "the native export must return the FreeBSD int status"
    );
    assert!(
        bsd.contains("hdtr") && bsd.contains("sbytes") && bsd.contains("flags"),
        "the native export must take headers/trailers, sbytes and flags"
    );
    assert_eq!(
        core::mem::size_of::<SfHdtr>(),
        32,
        "struct sf_hdtr is two pointers and two ints on the 64-bit targets"
    );

    let linux = read("src/personality_linux/sendfile.rs");
    assert!(
        linux.contains("fn sendfile("),
        "the four-argument transfer stays in the Linux personality"
    );
    assert_eq!(
        parameter_count(&linux, "fn sendfile("),
        4,
        "the Linux personality keeps the four-argument transfer"
    );
    assert!(
        !linux.contains("no_mangle"),
        "the Linux four-argument sendfile must not be an unqualified native export"
    );
}

/// A fake file and socket seam.
struct FakeIo {
    data: Vec<u8>,
    reads: Vec<(i32, i64, usize)>,
    out: Vec<u8>,
    limit: Option<usize>,
}

impl FakeIo {
    fn new(data: &[u8]) -> Self {
        Self {
            data: data.to_vec(),
            reads: Vec::new(),
            out: Vec::new(),
            limit: None,
        }
    }

    fn with_limit(data: &[u8], limit: usize) -> Self {
        Self {
            data: data.to_vec(),
            reads: Vec::new(),
            out: Vec::new(),
            limit: Some(limit),
        }
    }
}

impl SendFileIo for FakeIo {
    fn pread(&mut self, fd: c_int, buffer: &mut [u8], offset: i64) -> Result<usize, Errno> {
        self.reads.push((fd, offset, buffer.len()));
        let start = match usize::try_from(offset) {
            Ok(value) => value,
            Err(_) => return Err(Errno::from_generated(EINVAL)),
        };
        if start >= self.data.len() {
            return Ok(0);
        }
        let available = &self.data[start..];
        let count = available.len().min(buffer.len());
        buffer[..count].copy_from_slice(&available[..count]);
        Ok(count)
    }

    fn write(&mut self, _fd: c_int, buffer: &[u8]) -> Result<usize, Errno> {
        if let Some(limit) = self.limit {
            if self.out.len() >= limit {
                return Err(Errno::from_generated(EAGAIN));
            }
            let room = limit.saturating_sub(self.out.len());
            let count = room.min(buffer.len());
            self.out.extend_from_slice(&buffer[..count]);
            return Ok(count);
        }
        self.out.extend_from_slice(buffer);
        Ok(buffer.len())
    }
}

#[test]
fn freebsd_sendfile_sends_to_eof_from_the_by_value_offset() {
    let mut io = FakeIo::new(b"0123456789");
    let mut sbytes = -1i64;

    sendfile_impl(&mut io, 3, 4, 2, 0, None, &mut sbytes, 0).unwrap();

    assert_eq!(io.out, b"23456789");
    assert_eq!(sbytes, 8);
    assert_eq!(io.reads, vec![(3, 2, BOUNCE)]);
}

#[test]
fn freebsd_sendfile_honours_nbytes_and_advances_the_read_offset() {
    let data = vec![b'z'; BOUNCE.saturating_add(10)];
    let mut io = FakeIo::new(&data);
    let mut sbytes = 0i64;

    sendfile_impl(&mut io, 5, 6, 7, 0, None, &mut sbytes, 0).unwrap();

    assert_eq!(sbytes, i64::try_from(BOUNCE.saturating_add(3)).unwrap());
    assert_eq!(io.out.len(), BOUNCE.saturating_add(3));
    assert_eq!(io.reads.len(), 2);
    assert_eq!(io.reads[0].1, 7);
    assert_eq!(
        io.reads[1].1,
        i64::try_from(BOUNCE.saturating_add(7)).unwrap()
    );
}

#[test]
fn freebsd_sendfile_stops_at_nbytes() {
    let mut io = FakeIo::new(b"0123456789");
    let mut sbytes = 0i64;

    sendfile_impl(&mut io, 1, 2, 4, 3, None, &mut sbytes, 0).unwrap();

    assert_eq!(io.out, b"456");
    assert_eq!(sbytes, 3);
}

#[test]
fn freebsd_sendfile_emits_headers_before_the_file_and_trailers_after() {
    let headers: &[&[u8]] = &[b"HEAD:", b"X"];
    let trailers: &[&[u8]] = &[b":TAIL"];
    let hdtr = SendFileVecs { headers, trailers };
    let mut io = FakeIo::new(b"payload");
    let mut sbytes = 0i64;

    sendfile_impl(&mut io, 1, 2, 0, 0, Some(&hdtr), &mut sbytes, 0).unwrap();

    assert_eq!(io.out, b"HEAD:Xpayload:TAIL");
    assert_eq!(sbytes, 18);
}

#[test]
fn freebsd_sendfile_rejects_a_negative_offset_without_touching_sbytes() {
    let mut io = FakeIo::new(b"x");
    let mut sbytes = 99i64;

    let result = sendfile_impl(&mut io, 1, 2, -1, 0, None, &mut sbytes, 0);

    assert_eq!(result, Err(Errno::from_generated(EINVAL)));
    assert_eq!(sbytes, 0);
    assert!(io.reads.is_empty());
}

#[test]
fn freebsd_sendfile_reports_eagain_with_the_partial_socket_count() {
    let headers: &[&[u8]] = &[b"HD"];
    let hdtr = SendFileVecs {
        headers,
        trailers: &[],
    };
    let mut io = FakeIo::with_limit(b"abcdefgh", 5);
    let mut sbytes = 0i64;

    let result = sendfile_impl(&mut io, 1, 2, 0, 0, Some(&hdtr), &mut sbytes, 0);

    assert_eq!(result, Err(Errno::from_generated(EAGAIN)));
    assert_eq!(io.out, b"HDabc");
    assert_eq!(sbytes, 5);
}

#[test]
fn freebsd_sendfile_of_an_empty_file_reports_zero_bytes() {
    let mut io = FakeIo::new(b"");
    let mut sbytes = 99i64;

    sendfile_impl(&mut io, 1, 2, 0, 0, None, &mut sbytes, 0).unwrap();

    assert_eq!(sbytes, 0);
    assert!(io.out.is_empty());
}

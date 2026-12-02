// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K612 mock-syscall tests for the kernel-backed `rand:` source.

use raven_abi::errno::Errno;

use super::*;

/// A syscall mock that either returns a scripted byte count/error or fills with a pattern.
struct MockRandom {
    result: Result<usize, Errno>,
    calls: usize,
}

impl MockRandom {
    fn new(result: Result<usize, Errno>) -> Self {
        Self { result, calls: 0 }
    }
}

impl GetRandom for MockRandom {
    fn getrandom(&mut self, out: &mut [u8]) -> Result<usize, Errno> {
        self.calls += 1;
        let filled = self.result?;
        for (index, byte) in out.iter_mut().take(filled).enumerate() {
            *byte = (index as u8).wrapping_add(1);
        }
        Ok(filled)
    }
}

#[test]
fn eagain_is_returned_without_producing_bytes() {
    let mut source = Source::new(MockRandom::new(Err(Errno::EAGAIN)));
    let mut buffer = [0u8; 16];
    assert_eq!(source.fill(&mut buffer), Err(Errno::EAGAIN));
    assert_eq!(buffer, [0u8; 16]);
}

#[test]
fn enosys_is_returned_without_producing_bytes() {
    let mut source = Source::new(MockRandom::new(Err(Errno::ENOSYS)));
    let mut buffer = [0u8; 16];
    assert_eq!(source.fill(&mut buffer), Err(Errno::ENOSYS));
    assert_eq!(buffer, [0u8; 16]);
}

#[test]
fn kernel_bytes_are_returned_exactly() {
    let mut source = Source::new(MockRandom::new(Ok(16)));
    let mut buffer = [0u8; 16];
    assert_eq!(source.fill(&mut buffer), Ok(16));
    let expected: Vec<u8> = (1..=16).collect();
    assert_eq!(buffer.to_vec(), expected);
}

#[test]
fn short_read_is_an_error() {
    let mut source = Source::new(MockRandom::new(Ok(15)));
    let mut buffer = [0u8; 16];
    assert_eq!(source.fill(&mut buffer), Err(Errno::EIO));
}

#[test]
fn empty_read_does_not_call_the_syscall() {
    let mut source = Source::new(MockRandom::new(Ok(0)));
    assert_eq!(source.fill(&mut []), Ok(0));
    assert_eq!(source.source().calls, 0);
}

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `getentropy`, `getrandom` and seed tests over a controllable kernel seam.

use super::*;

use crate::backend::FakeSys;
use crate::platform::Platform;

enum Reply {
    Bytes(Vec<u8>),
    Short,
    Error(Errno),
}

struct Mock {
    reply: Reply,
}

impl Mock {
    fn bytes(bytes: &[u8]) -> Self {
        Self {
            reply: Reply::Bytes(bytes.to_vec()),
        }
    }

    fn short() -> Self {
        Self {
            reply: Reply::Short,
        }
    }

    fn error(error: Errno) -> Self {
        Self {
            reply: Reply::Error(error),
        }
    }
}

impl KernelRandom for Mock {
    fn getrandom(&self, buf: &mut [u8], _flags: u32) -> Result<usize, Errno> {
        match &self.reply {
            Reply::Bytes(bytes) => {
                let count = bytes.len().min(buf.len());
                if let (Some(destination), Some(source)) =
                    (buf.get_mut(..count), bytes.get(..count))
                {
                    destination.copy_from_slice(source);
                }
                Ok(count)
            }
            Reply::Short => Ok(buf.len().saturating_sub(1)),
            Reply::Error(error) => Err(*error),
        }
    }
}

#[test]
fn kernel_bytes_are_accepted_and_mark_strong() {
    let mut buffer = [0u8; 256];
    getentropy_from(&Mock::bytes(&[0x5a; 256]), &mut buffer).expect("256");
    assert!(buffer.iter().all(|&byte| byte == 0x5a));
    assert!(!entropy_weak());
}

#[test]
fn two_hundred_fifty_seven_is_eio() {
    let mut buffer = [0u8; 257];
    assert_eq!(
        getentropy_from(&Mock::bytes(&[]), &mut buffer),
        Err(Errno::EIO)
    );
    assert_eq!(GETENTROPY_MAX, 256);
}

#[test]
fn zero_length_is_a_success_without_a_kernel_read() {
    let mut buffer = [0u8; 0];
    assert_eq!(
        getentropy_from(&Mock::error(Errno::ENOSYS), &mut buffer),
        Ok(())
    );
}

#[test]
fn short_kernel_read_is_eio() {
    let mut buffer = [0u8; 8];
    assert_eq!(
        getentropy_from(&Mock::short(), &mut buffer),
        Err(Errno::EIO)
    );
    assert!(entropy_weak());
}

#[test]
fn enosys_fails_closed() {
    let mut buffer = [0xffu8; 8];
    assert_eq!(
        getentropy_from(&Mock::error(Errno::ENOSYS), &mut buffer),
        Err(Errno::ENOSYS)
    );
    assert_eq!(buffer, [0xffu8; 8]);
    assert!(entropy_weak());
}

#[test]
fn eagain_fails_closed() {
    let mut buffer = [0u8; 8];
    assert_eq!(
        getentropy_from(&Mock::error(Errno::EAGAIN), &mut buffer),
        Err(Errno::EAGAIN)
    );
    assert!(entropy_weak());
}

#[test]
fn getrandom_uses_the_kernel_and_chunks_a_long_request() {
    let mut buffer = [0u8; 300];
    assert_eq!(
        getrandom_from(&Mock::bytes(&[7; 300]), &mut buffer, 0),
        Ok(300)
    );
    assert!(buffer.iter().all(|&byte| byte == 7));
}

#[test]
fn getrandom_short_chunk_is_eio() {
    let mut buffer = [0u8; 8];
    assert_eq!(
        getrandom_from(&Mock::short(), &mut buffer, 0),
        Err(Errno::EIO)
    );
}

#[test]
fn getrandom_rejects_unknown_flags() {
    let mut buffer = [0u8; 8];
    assert_eq!(
        getrandom_from(&Mock::bytes(&[0; 8]), &mut buffer, 0x8000),
        Err(Errno::EINVAL)
    );
}

#[test]
fn seed_is_32_bytes_from_the_kernel_without_clock_mixing() {
    let first = seed_from(&Mock::bytes(&[7; 32])).expect("seed");
    let second = seed_from(&Mock::bytes(&[7; 32])).expect("seed");
    assert_eq!(first, [7u8; 32]);
    assert_eq!(first, second);
}

#[test]
fn entropy_is_weak_before_a_strong_kernel_read() {
    assert!(entropy_weak());
}

#[test]
fn read_rand_returns_the_bytes() {
    let fake = FakeSys::new();
    fake.rand(b"abcdefgh");
    let platform = Platform::new(fake);
    assert_eq!(read_rand(&platform, 8), Ok(b"abcdefgh".to_vec()));
}

#[test]
fn a_rand_scheme_is_not_a_crypto_fallback() {
    // The kernel GETRANDOM is the only crypto seed. A `rand:` scheme with bytes must not be
    // used when the kernel call fails; the call fails closed with the kernel error.
    let fake = FakeSys::new();
    fake.rand(&[0x5a; 16]);
    let platform = Platform::new(fake);
    let mut buffer = [0u8; 16];
    assert_eq!(getentropy(&platform, &mut buffer), Err(Errno::ENOSYS));
    assert!(buffer.iter().all(|byte| *byte == 0));
}

#[test]
fn getrandom_public_path_also_fails_closed() {
    let fake = FakeSys::new();
    fake.rand(&[0x5a; 16]);
    let platform = Platform::new(fake);
    let mut buffer = [0u8; 16];
    assert_eq!(getrandom(&platform, &mut buffer, 0), Err(Errno::ENOSYS));
    assert!(buffer.iter().all(|byte| *byte == 0));
}

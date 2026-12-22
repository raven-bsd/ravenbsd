// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Wire vectors and storage for the simulated Classic keyboard.

use pi4_radio::storage::Slot;
use raven_pi4::bluetooth::Error;

pub const PEER: [u8; 6] = [2, 1, 2, 3, 4, 5];
pub const CONNECT: [u8; 14] = [4, 3, 11, 0, 9, 0, 2, 1, 2, 3, 4, 5, 1, 0];
pub const KEY_REQUEST: [u8; 9] = [4, 0x17, 6, 2, 1, 2, 3, 4, 5];
pub const AUTH: [u8; 6] = [4, 6, 3, 0, 9, 0];
pub const ENCRYPT: [u8; 7] = [4, 8, 4, 0, 9, 0, 1];

pub struct TestSlot<const N: usize>(pub Option<[u8; N]>);
impl<const N: usize> Slot<N> for TestSlot<N> {
    fn read(&self) -> Result<Option<[u8; N]>, Error> {
        Ok(self.0)
    }

    fn insert(&mut self, record: &[u8; N]) -> Result<(), Error> {
        if self.0.is_some() || record.windows(16).any(|s| s == [37; 16]) {
            return Err(Error::Identity);
        }
        self.0 = Some(*record);
        Ok(())
    }

    fn erase(&mut self) -> Result<(), Error> {
        self.0 = None;
        Ok(())
    }
}

pub fn report(cid: u16) -> [u8; 19] {
    let [a, b] = cid.to_le_bytes();
    [
        2, 9, 0x20, 14, 0, 10, 0, a, b, 0xa1, 1, 0, 0, 4, 0, 0, 0, 0, 0,
    ]
}

pub fn signal(code: u8, id: u8, words: &[u16]) -> ([u8; 25], usize) {
    let n = words.len() * 2;
    let mut p = [0; 25];
    p[..13].copy_from_slice(&[
        2,
        9,
        0x20,
        8 + n as u8,
        0,
        4 + n as u8,
        0,
        1,
        0,
        code,
        id,
        n as u8,
        0,
    ]);
    for (dst, word) in p[13..].chunks_exact_mut(2).zip(words) {
        dst.copy_from_slice(&word.to_le_bytes());
    }
    (p, 13 + n)
}

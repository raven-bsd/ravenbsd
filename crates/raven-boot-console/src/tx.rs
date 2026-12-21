// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! PL011 transmit decisions, with register access supplied by the kernel.

/// Change only the selected causes on a shared UART interrupt line.
pub const fn interrupt_mask(current: u32, bits: u32, enabled: bool) -> u32 {
    if enabled {
        current | bits
    } else {
        current & !bits
    }
}

/// A full FIFO defers this byte to the next transmit interrupt.
fn send(byte: u8, put: impl FnOnce(u8) -> bool) -> bool {
    put(byte)
}

/// Bounded serial mirror. Store original bytes; CR insertion happens at
/// dequeue so a write never needs more than its original length in the ring.
pub struct Transmitter<const N: usize> {
    bytes: [u8; N],
    head: usize,
    len: usize,
    inserted_cr: bool,
}

impl<const N: usize> Default for Transmitter<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Transmitter<N> {
    /// Create an idle transmitter.
    pub const fn new() -> Self {
        assert!(N.is_power_of_two());
        Self {
            bytes: [0; N],
            head: 0,
            len: 0,
            inserted_cr: false,
        }
    }

    /// Original bytes still awaiting transmission, including a split LF.
    pub const fn pending(&self) -> usize {
        self.len
    }

    /// Space available for atomic admission.
    pub const fn available(&self) -> usize {
        N - self.len
    }

    /// Admit a complete write or leave the queue untouched.
    pub fn enqueue(&mut self, data: &[u8]) -> bool {
        if data.len() > self.available() {
            return false;
        }
        let tail = (self.head + self.len) & (N - 1);
        let first = data.len().min(N - tail);
        self.bytes[tail..tail + first].copy_from_slice(&data[..first]);
        self.bytes[..data.len() - first].copy_from_slice(&data[first..]);
        self.len += data.len();
        true
    }

    /// Fill at most `budget` hardware slots. Return wire bytes accepted.
    /// The caller checks `pending()` under the same lock before masking TX.
    pub fn service(&mut self, budget: usize, mut put: impl FnMut(u8) -> bool) -> usize {
        let mut written = 0;
        while written < budget && self.len != 0 {
            let byte = self.bytes[self.head];
            let insert = byte == b'\n' && !self.inserted_cr;
            if !send(if insert { b'\r' } else { byte }, &mut put) {
                break;
            }
            written += 1;
            self.inserted_cr = insert;
            if !insert {
                self.head = (self.head + 1) & (N - 1);
                self.len -= 1;
            }
        }
        written
    }
}

#[cfg(test)]
#[path = "tx_ut.rs"]
mod tests;

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! One VideoCore slot arena per boot. Only devd supplies DMA_INFO.
use raven_abi::{errno::Errno, syscall::DMA_INFO_WINDOW};

/// Mailbox publication is irreversible until firmware reset.
pub struct Slots(Option<u32>);

impl Slots {
    /// Validate the complete Normal-NC window, including the last byte.
    pub fn new(bus: u64, len: u64, flags: u32) -> Result<Self, Errno> {
        if len != 524288
            || flags != DMA_INFO_WINDOW
            || bus & 4095 != 0
            || !(0xc000_0000..=0xfff8_0000).contains(&bus)
        {
            return Err(Errno::EINVAL);
        }
        Ok(Self(Some(bus as u32 | 3)))
    }

    /// Only the first INIT event can write the fixed channel 3 word.
    pub fn take_word(&mut self) -> Option<u32> {
        self.0.take()
    }
}

#[cfg(test)]
#[path = "vchiq_ut.rs"]
mod tests;

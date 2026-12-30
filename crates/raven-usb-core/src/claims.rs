// SPDX-License-Identifier: BSD-3-Clause
//! Controller-local interface ownership. No bus addresses cross the class boundary.
use crate::{Configuration, Interface};
use alloc::vec::Vec;

/// A claim becomes invalid on release or slot removal, even after slot reuse.
#[derive(Debug, PartialEq, Eq)]
pub struct Claim {
    slot: u8,
    number: u8,
    generation: u64,
}
impl Claim {
    pub fn slot(&self) -> u8 {
        self.slot
    }
    pub fn number(&self) -> u8 {
        self.number
    }
}

#[derive(Default)]
pub struct Claims {
    next: u64,
    devices: Vec<(u8, Configuration)>,
    active: Vec<(u8, u8, u64)>,
}

impl Claims {
    /// Active configuration for class matching before claiming interfaces.
    pub fn configuration(&self, slot: u8) -> Option<&Configuration> {
        self.devices.iter().find(|d| d.0 == slot).map(|d| &d.1)
    }
    pub fn attach(&mut self, slot: u8, config: Configuration) -> bool {
        if slot == 0 || self.devices.iter().any(|d| d.0 == slot) {
            return false;
        }
        self.devices.push((slot, config));
        true
    }

    pub fn claim(&mut self, slot: u8, number: u8) -> Option<Claim> {
        self.devices
            .iter()
            .find(|d| d.0 == slot)?
            .1
            .interface(number, 0)?;
        if self.active.iter().any(|v| (v.0, v.1) == (slot, number)) {
            return None;
        }
        self.next = self.next.checked_add(1)?;
        self.active.push((slot, number, self.next));
        Some(Claim {
            slot,
            number,
            generation: self.next,
        })
    }

    pub fn interface(&self, claim: &Claim, alternate: u8) -> Option<&Interface> {
        if !self
            .active
            .contains(&(claim.slot, claim.number, claim.generation))
        {
            return None;
        }
        self.devices
            .iter()
            .find(|d| d.0 == claim.slot)?
            .1
            .interface(claim.number, alternate)
    }

    pub fn release(&mut self, claim: Claim) {
        self.active.retain(|v| v.2 != claim.generation);
    }

    pub fn detach(&mut self, slot: u8) {
        self.active.retain(|v| v.0 != slot);
        self.devices.retain(|d| d.0 != slot);
    }
}

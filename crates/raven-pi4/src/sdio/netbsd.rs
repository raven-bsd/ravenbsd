// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Selected-card transport for NetBSD's `sdmmc_chip_exec_command`.

use super::{Card, CommandHost, Error, FunctionInventory, IO_BLOCK_MAX, cmd53, r5};
use crate::{ResponseKind, command::encode_registers};

/// Exclusive selected card after transferring function management to NetBSD.
/// NetBSD owns CMD53 segmentation and configuration of FBR and IOEx.
pub struct NetbsdCard<'a, H> {
    card: Card<'a, H>,
    inventory: FunctionInventory,
}

impl<'a, H: CommandHost> Card<'a, H> {
    /// Hand off a selected card before any Rust function claim. Consume the
    /// original owner so two sets of function state cannot coexist.
    pub fn into_netbsd(mut self) -> Result<NetbsdCard<'a, H>, Error> {
        if self.retired {
            return Err(Error::RecoveryRequired);
        }
        if self.configured.iter().any(Option::is_some) {
            return Err(Error::Range);
        }
        let inventory = self.inventory()?;
        Ok(NetbsdCard {
            card: self,
            inventory,
        })
    }
}

impl<H: CommandHost> NetbsdCard<'_, H> {
    /// Read-only inventory verified before handoff.
    pub fn inventory(&self) -> &FunctionInventory {
        &self.inventory
    }

    /// Relative card address already selected by CMD7.
    pub fn relative_address(&self) -> u16 {
        self.card.rca
    }

    /// Largest SDIO PIO block this transport accepts.
    pub fn max_block_size(&self) -> u16 {
        IO_BLOCK_MAX
    }

    /// Program the owner's SDHCI card-interrupt status and signal enables.
    pub fn set_card_interrupt(&mut self, enable: bool) -> Result<(), Error> {
        self.card.host.set_card_interrupt(enable)
    }

    /// Issue one donor CMD52 or CMD53. Return the complete R5 on success.
    /// No other command class or SD memory access is part of this handoff.
    pub fn execute(
        &mut self,
        opcode: u16,
        argument: u32,
        block_size: u16,
        data: &mut [u8],
    ) -> Result<u32, Error> {
        let function = ((argument >> 28) & 7) as u8;
        if function > self.card.functions {
            return Err(Error::Range);
        }
        let command = match opcode {
            52 if block_size == 0 && data.is_empty() => {
                encode_registers(52, argument, ResponseKind::R1, None)
            }
            52 => return Err(Error::Range),
            53 => {
                let command = cmd53(argument, block_size, data.len())?;
                let register = (argument >> 9) & 0x1ffff;
                if argument & (1 << 26) != 0 && data.len() > (0x20000 - register) as usize {
                    return Err(Error::Range);
                }
                command
            }
            _ => return Err(Error::Unsupported),
        };
        let response = self.card.host.issue(command, data)?;
        r5(response)?;
        Ok(response)
    }
}

/// Exclusive selected-card handle detached from a transient `CommandHost` borrow.
/// Preserves the handoff invariant: only one function owner exists for this RCA.
pub struct NetbsdSession {
    rca: u16,
    functions: u8,
}

impl<H: CommandHost> NetbsdCard<'_, H> {
    /// Detach the exclusive handoff from its transient host borrow so a C owner
    /// can issue each command against a fresh borrow of the same register window.
    pub fn into_session(self) -> (NetbsdSession, FunctionInventory) {
        (
            NetbsdSession {
                rca: self.card.rca,
                functions: self.card.functions,
            },
            self.inventory,
        )
    }
}

impl NetbsdSession {
    /// Relative card address already selected by CMD7.
    pub fn relative_address(&self) -> u16 {
        self.rca
    }

    /// Largest SDIO PIO block this transport accepts.
    pub fn max_block_size(&self) -> u16 {
        IO_BLOCK_MAX
    }

    /// Program the owner's SDHCI card-interrupt status and signal enables.
    pub fn set_card_interrupt(
        &self,
        host: &mut impl CommandHost,
        enable: bool,
    ) -> Result<(), Error> {
        host.set_card_interrupt(enable)
    }

    /// Issue one donor CMD52 or CMD53 on `host`. Return the complete R5 on success.
    pub fn execute(
        &self,
        host: &mut impl CommandHost,
        opcode: u16,
        argument: u32,
        block_size: u16,
        data: &mut [u8],
    ) -> Result<u32, Error> {
        let function = ((argument >> 28) & 7) as u8;
        if function > self.functions {
            return Err(Error::Range);
        }
        let command = match opcode {
            52 if block_size == 0 && data.is_empty() => {
                encode_registers(52, argument, ResponseKind::R1, None)
            }
            52 => return Err(Error::Range),
            53 => {
                let command = cmd53(argument, block_size, data.len())?;
                let register = (argument >> 9) & 0x1ffff;
                if argument & (1 << 26) != 0 && data.len() > (0x20000 - register) as usize {
                    return Err(Error::Range);
                }
                command
            }
            _ => return Err(Error::Unsupported),
        };
        let response = host.issue(command, data)?;
        r5(response)?;
        Ok(response)
    }
}

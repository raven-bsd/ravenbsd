// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The platform owner's exclusive AUX register and interrupt capabilities.

use raven_abi::{
    errno::Errno,
    types::{Handle, clock},
};
use raven_driver::{Irq, MmioRegion, PAGE};
use raven_pi4::bluetooth::{Aux, AuxInterrupt, Error, Identity, ShutdownGpio, probe_identity};
use raven_plat::Mailbox;

#[cfg(feature = "bluetooth-service")]
pub mod endpoint;
#[cfg(feature = "bluetooth-service")]
pub mod service;

use crate::{
    recovery::{RecoveryError, cycle_power},
    resources::AuxResources,
};

struct LevelIrq(Irq);

impl AuxInterrupt for LevelIrq {
    fn wait(&mut self, timeout_ms: u32) -> Result<(), Error> {
        match self.0.wait(u64::from(timeout_ms) * 1_000_000) {
            Ok(0) => Err(Error::Timeout),
            Ok(_) => Ok(()),
            Err(_) => Err(Error::Transport),
        }
    }

    fn ack(&mut self) -> Result<(), Error> {
        self.0.ack().map_err(|_| Error::Transport)
    }
}

/// Exclusive mini-UART owner. Neither handle is shared with another service.
pub struct OwnedAux {
    registers: MmioRegion,
    mapping: Handle,
    irq: LevelIrq,
}

impl OwnedAux {
    /// Consume both transferred handles. Release both if mapping fails.
    pub fn from_grants(grant: AuxResources) -> Result<Self, Errno> {
        let mapping = Handle(grant.registers.handle);
        let irq = Handle(grant.irq);
        let registers = raven_rt::map_mmio_mut(mapping, PAGE).and_then(|bytes| {
            MmioRegion::with_offset(bytes, 0, grant.registers.len).map_err(|_| Errno::EINVAL)
        });
        match registers {
            Ok(registers) => Ok(Self {
                registers,
                mapping,
                irq: LevelIrq(Irq::new(irq)),
            }),
            Err(error) => {
                let _ = raven_rt::handle_close(irq);
                let _ = raven_rt::handle_close(mapping);
                Err(error)
            }
        }
    }

    /// Identify the current ROM with receive interrupt delivery. This
    /// bootstrap entry point sends no patch, radio commands or GPIO writes.
    pub fn identify(&mut self, core_hz: u32, budget_ms: u32) -> Result<Identity, Error> {
        let mut aux = uart(&mut self.registers);
        let deadline = now()?.saturating_add(u64::from(budget_ms));
        let result = (|| {
            aux.configure(core_hz, 115_200)?;
            probe_identity(&mut |command, event, limit| {
                let end = deadline.min(now()?.saturating_add(u64::from(limit)));
                aux.exchange_irq(
                    command,
                    event,
                    || Ok(u32::try_from(end.saturating_sub(now()?)).unwrap_or(u32::MAX)),
                    &mut self.irq,
                )
            })
        })();
        if result.is_err() {
            aux.quiesce()?;
        }
        result
    }

    /// Power-cycle the same exclusive controller and verify its ROM before
    /// handing control back to the platform's startup code.
    pub fn recover(
        &mut self,
        mailbox: &mut impl Mailbox,
        shutdown: ShutdownGpio,
        core_hz: u32,
        budget_ms: u32,
    ) -> Result<(), RecoveryError> {
        let deadline = now()
            .map_err(RecoveryError::Controller)?
            .saturating_add(u64::from(budget_ms));
        uart(&mut self.registers)
            .quiesce()
            .map_err(RecoveryError::Controller)?;
        cycle_power(shutdown, mailbox, deadline, now, |ms| {
            raven_rt::nanosleep(ms * 1_000_000).map_err(|_| Error::Transport)
        })?;
        let left = deadline.saturating_sub(now().map_err(RecoveryError::Controller)?);
        let identity = self
            .identify(core_hz, left as u32)
            .map_err(RecoveryError::Controller)?;
        identity
            .patch
            .ok_or(RecoveryError::Controller(Error::Identity))?;
        Ok(())
    }

    /// Attach the private post-mount service without transferring either
    /// platform handle. The identification-only profile does not call it.
    #[cfg(feature = "bluetooth-service")]
    pub fn attach<'a, B: pi4_radio::keyboard::Bonds>(
        &'a mut self,
        client: &raven_scheme::Client,
        start: pi4_radio::session::Bootstrap<'_>,
        keys: &'a mut pi4_radio::keyboard::KeyboardService<B>,
    ) -> pi4_radio::session::Attachment<
        'a,
        impl FnMut(usize, Option<u32>) -> Result<u32, Error> + 'a,
        impl AuxInterrupt + 'a,
        B,
    > {
        pi4_radio::session::attach(
            client,
            start,
            uart(&mut self.registers),
            &mut self.irq,
            keys,
            &|| now().map_err(|_| Errno::EIO),
            |ms| raven_rt::nanosleep(u64::from(ms) * 1_000_000).map_err(|_| Error::Transport),
        )
    }
}

impl Drop for OwnedAux {
    fn drop(&mut self) {
        let _ = uart(&mut self.registers).quiesce();
        let _ = raven_rt::handle_close(self.irq.0.handle());
        let _ = raven_rt::handle_close(self.mapping);
    }
}

fn uart(
    registers: &mut MmioRegion,
) -> Aux<impl FnMut(usize, Option<u32>) -> Result<u32, Error> + '_> {
    Aux::new(move |offset, value| match value {
        Some(word) => registers
            .write_u32(offset, word)
            .map(|_| 0)
            .map_err(|_| Error::Transport),
        None => registers.read_u32(offset).map_err(|_| Error::Transport),
    })
}

fn now() -> Result<u64, Error> {
    let ts = raven_rt::clock_get(clock::MONOTONIC).map_err(|_| Error::Transport)?;
    u64::try_from(
        ts.tv_sec
            .saturating_mul(1000)
            .saturating_add(ts.tv_nsec / 1_000_000),
    )
    .map_err(|_| Error::Transport)
}

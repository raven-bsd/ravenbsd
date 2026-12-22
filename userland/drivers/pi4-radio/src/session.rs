// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Private Bluetooth service bound to one platform-owned UART and IRQ.

use raven_abi::errno::Errno;
use raven_pi4::bluetooth::{Aux, AuxInterrupt, AuxRx, Error, enable_page_scan};
use raven_scheme::{Client, Handler, Kernel};
use usb_hid::KeyEvents;

use crate::{
    firmware::{BluetoothStartError, bluetooth, install_bluetooth},
    keyboard::{Bonds, ControllerInput, KeyboardService},
};

/// Trusted parameters for one post-mount startup or reload.
pub struct Bootstrap<'a> {
    /// Primary compatibility from the verified live device tree.
    pub board: &'a str,
    /// Private space for the authenticated inventory and HCD image.
    pub space: &'a mut [u8],
    /// Absolute monotonic deadline for reads, commands and settling.
    pub deadline_ms: u64,
}

/// A live controller session. The owner retains the keyboard and its bond
/// store across sessions; the H4 parser, IRQ state and credits are fresh.
pub struct BluetoothLink<'a, F, I, B>
where
    F: FnMut(usize, Option<u32>) -> Result<u32, Error>,
    I: AuxInterrupt,
    B: Bonds,
{
    uart: AuxRx<F>,
    irq: &'a mut I,
    keys: &'a mut KeyboardService<B>,
    input: ControllerInput,
    now_ms: &'a dyn Fn() -> Result<u64, Errno>,
}

/// Result of attaching a fresh private UART session to the keyboard.
pub type Attachment<'a, F, I, B> = Result<BluetoothLink<'a, F, I, B>, BluetoothStartError>;

/// Authenticate the package, install on the exclusive UART via its IRQ,
/// then enter the private keyboard session. Acquire the UART in bootstrap
/// configuration after a verified platform reset when reattaching.
pub fn attach<'a, F, I, B>(
    client: &Client<impl Kernel>,
    start: Bootstrap<'_>,
    mut aux: Aux<F>,
    irq: &'a mut I,
    keys: &'a mut KeyboardService<B>,
    now_ms: &'a dyn Fn() -> Result<u64, Errno>,
    delay_ms: impl FnMut(u32) -> Result<(), Error>,
) -> Attachment<'a, F, I, B>
where
    F: FnMut(usize, Option<u32>) -> Result<u32, Error>,
    I: AuxInterrupt,
    B: Bonds,
{
    use BluetoothStartError::{BeforeInstall, RecoveryRequired};
    let check_deadline = || {
        if now_ms()? >= start.deadline_ms {
            return Err(Errno::ETIMEDOUT);
        }
        Ok(())
    };
    check_deadline().map_err(BeforeInstall)?;
    if !keys
        .has_approved_bond()
        .map_err(|_| BeforeInstall(Errno::EIO))?
    {
        return Err(BeforeInstall(Errno::EACCES));
    }
    let patch =
        bluetooth(client, start.board, start.space, check_deadline).map_err(BeforeInstall)?;
    let clock = || now_ms().map_err(|_| Error::Transport);
    let input = {
        let mut exchange = |frame: &[u8], reply: &mut [u8], limit: u32| {
            let end = start
                .deadline_ms
                .min(clock()?.saturating_add(u64::from(limit)));
            aux.exchange_irq(
                frame,
                reply,
                || Ok(u32::try_from(end.saturating_sub(clock()?)).unwrap_or(u32::MAX)),
                irq,
            )
        };
        (|| {
            install_bluetooth(patch, start.deadline_ms, clock, delay_ms, &mut exchange)?;
            let input = ControllerInput::open_private(&mut exchange)?;
            enable_page_scan(&mut exchange)?;
            Ok(input)
        })()
    };
    match input {
        Ok(input) => {
            let uart = aux.receive_irq().map_err(RecoveryRequired)?;
            Ok(BluetoothLink {
                uart,
                irq,
                keys,
                input,
                now_ms,
            })
        }
        Err(error) => {
            aux.quiesce().map_err(RecoveryRequired)?;
            Err(RecoveryRequired(error))
        }
    }
}

impl<F, I, B> BluetoothLink<'_, F, I, B>
where
    F: FnMut(usize, Option<u32>) -> Result<u32, Error>,
    I: AuxInterrupt,
    B: Bonds,
{
    /// Register or dispatch the restricted `btkbd:` endpoint. Only decoded
    /// input is exposed by this handler.
    pub fn console(&mut self) -> &mut impl Handler {
        self.keys
    }

    /// Drain the console queue from a co-located input consumer.
    pub fn read(&mut self, out: &mut [u8]) -> usize {
        self.keys.read(out)
    }

    /// Initiate HID channel setup after fresh authenticated encryption.
    pub fn start_hid(&mut self) -> Result<(), Error> {
        self.keys.start_hid()
    }

    /// Handle one bounded UART wakeup. A quiet poll leaves the session
    /// intact. An expired HCI deadline or protocol error retires input and
    /// disables UART; the owner must recover the controller before reattaching.
    pub fn service(
        &mut self,
        timeout_ms: u32,
        mut emit: impl FnMut(KeyEvents),
    ) -> Result<bool, Error> {
        if self.input.is_retired() {
            return Err(Error::Transport);
        }
        let result = self.service_irq(timeout_ms, &mut emit);
        if result.is_err() {
            emit(self.input.retire(self.keys));
            self.uart.quiesce()?;
            self.irq.ack()?;
        }
        result
    }

    fn service_irq(
        &mut self,
        timeout_ms: u32,
        mut emit: impl FnMut(KeyEvents),
    ) -> Result<bool, Error> {
        self.wait_budget(timeout_ms)?;
        if timeout_ms == 0 {
            return Ok(false);
        }
        self.queue_tx()?;
        let wait_ms = self.wait_budget(timeout_ms)?;
        let interrupt = self.irq.wait(wait_ms);
        self.wait_budget(timeout_ms)?;
        match interrupt {
            Err(Error::Timeout) => return Ok(false),
            other => other?,
        }
        let mut fifo = [0; 32];
        let n = self.uart.drain(&mut fifo)?;
        self.wait_budget(timeout_ms)?;
        self.input.receive(self.keys, Ok(&fifo[..n]), &mut emit)?;
        self.queue_tx()?;
        self.uart.drain_tx(fifo.len())?;
        self.wait_budget(timeout_ms)?;
        self.irq.ack()?;
        Ok(true)
    }

    fn wait_budget(&mut self, limit_ms: u32) -> Result<u32, Error> {
        self.input
            .wait_budget((self.now_ms)().map_err(|_| Error::Transport)?, limit_ms)
    }

    fn queue_tx(&mut self) -> Result<(), Error> {
        if self.uart.tx_idle() {
            self.input.flush(self.keys, |packet| {
                self.uart
                    .queue_tx(packet)?
                    .then_some(())
                    .ok_or(Error::Transport)
            })?;
        }
        Ok(())
    }
}

impl<F, I, B> Drop for BluetoothLink<'_, F, I, B>
where
    F: FnMut(usize, Option<u32>) -> Result<u32, Error>,
    I: AuxInterrupt,
    B: Bonds,
{
    fn drop(&mut self) {
        let _ = self.input.retire(self.keys);
        if self.uart.quiesce().is_ok() {
            let _ = self.irq.ack();
        }
    }
}

// SPDX-License-Identifier: BSD-3-Clause AND ISC
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// SDMA boundary continuation follows NetBSD sys/dev/sdmmc/sdhc.c,
// sdhc_transfer_data_dma (single contiguous DMA segment):
// Copyright (c) 2006 Uwe Stuehler <uwe@openbsd.org>
//
// Permission to use, copy, modify, and distribute this software for any
// purpose with or without fee is hereby granted, provided that the above
// copyright notice and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
// WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
// MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
// ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
// WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
// ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
// OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

//! SDMA interrupt status handling shared by the register tests and board path.

use raven_abi::errno::Errno;
use raven_pi4::registers::{
    ERROR_STATUS_MASK, ErrorInterrupt, NORMAL_CMD_COMPLETE, NORMAL_ERROR_INTERRUPT,
    NORMAL_TRANSFER_COMPLETE, NormalInterrupt, Register,
};
use raven_pi4::transfer::{MultiBlockTransfer, TransferErrorKind, TransferEvent};

use crate::Host;

const DMA_BOUNDARY_INTERRUPT: u16 = 1 << 3;

/// Enable the controller's SDMA command, completion and error events.
pub fn enable_interrupts(host: &mut impl Host) {
    let normal = NORMAL_CMD_COMPLETE
        | NORMAL_TRANSFER_COMPLETE
        | NORMAL_ERROR_INTERRUPT
        | DMA_BOUNDARY_INTERRUPT;
    host.write(Register::NormalInterruptStatusEnable, u32::from(normal));
    host.write(Register::NormalInterruptSignalEnable, u32::from(normal));
    host.write(
        Register::ErrorInterruptStatusEnable,
        u32::from(ERROR_STATUS_MASK),
    );
    host.write(
        Register::ErrorInterruptSignalEnable,
        u32::from(ERROR_STATUS_MASK),
    );
}

/// Wait for all SDMA phases of one submitted command.
///
/// # Errors
/// Returns a device or interrupt failure, or `ETIMEDOUT` for a stalled command.
pub fn wait_complete(
    host: &mut impl Host,
    state: &mut MultiBlockTransfer,
    bus: u32,
    length: usize,
    mut wait: impl FnMut() -> Result<usize, Errno>,
    mut rearm: impl FnMut() -> Result<(), Errno>,
) -> Result<(), Errno> {
    let mut timeouts = 0;
    loop {
        let notified = wait()? != 0;
        // The level interrupt is masked by the kernel on delivery. Clear the
        // controller's status before IRQ_ACK unmasks it, including on completion.
        let event = poll(host, state, bus, length);
        if notified {
            rearm()?;
        }
        if matches!(event?, TransferEvent::Complete { .. }) {
            return Ok(());
        }
        if !notified {
            timeouts += 1;
            if timeouts == 3 {
                return Err(Errno::ETIMEDOUT);
            }
        }
    }
}

/// Consume and acknowledge one controller status snapshot.
///
/// # Errors
/// Returns the transfer-state error mapped to its disk-service errno.
pub fn poll(
    host: &mut impl Host,
    state: &mut MultiBlockTransfer,
    bus: u32,
    length: usize,
) -> Result<TransferEvent, Errno> {
    let normal = NormalInterrupt::from_raw(host.read(Register::NormalInterruptStatus) as u16);
    let errors = ErrorInterrupt::from_raw(host.read(Register::ErrorInterruptStatus) as u16);
    host.write(Register::NormalInterruptStatus, u32::from(normal.raw()));
    host.write(Register::ErrorInterruptStatus, u32::from(errors.raw()));
    let event = state
        .poll(normal, errors)
        .map_err(|error| transfer_errno(error.kind))?;
    // Completion wins over a simultaneous boundary interrupt. Otherwise SDMA
    // pauses at the programmed boundary until its current address is written
    // back, even when the next bytes belong to the same contiguous mapping.
    if !matches!(event, TransferEvent::Complete { .. })
        && normal.raw() & DMA_BOUNDARY_INTERRUPT != 0
    {
        let current = host.read(Register::DmaAddress);
        let end = u64::from(bus)
            .checked_add(length as u64)
            .ok_or(Errno::EINVAL)?;
        if current < bus || u64::from(current) > end {
            return Err(Errno::EIO);
        }
        if u64::from(current) < end {
            host.write(Register::DmaAddress, current);
        }
    }
    Ok(event)
}

fn transfer_errno(kind: TransferErrorKind) -> Errno {
    match kind {
        TransferErrorKind::CommandTimeout | TransferErrorKind::DataTimeout => Errno::ETIMEDOUT,
        TransferErrorKind::CommandCrc
        | TransferErrorKind::CommandEndBit
        | TransferErrorKind::CommandIndex
        | TransferErrorKind::DataCrc
        | TransferErrorKind::Adma
        | TransferErrorKind::Dma
        | TransferErrorKind::AutoCmd12
        | TransferErrorKind::Other => Errno::EIO,
        _ => Errno::EINVAL,
    }
}

#[cfg(test)]
#[path = "sdma_ut.rs"]
mod tests;

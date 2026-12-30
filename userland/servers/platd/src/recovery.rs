// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Private Bluetooth recovery, executed by the owner of both the expander
//! and the quiesced mini-UART. The `plat:` scheme has no power-cycle call.

use raven_abi::errno::Errno;
use raven_pi4::bluetooth::{Aux, Error, ShutdownGpio, probe_identity};
use raven_plat::Mailbox;

// Firmware expander numbering and tags: NetBSD vcprop.h and Raspberry Pi
// Linux drivers/gpio/gpio-raspberrypi-exp.c. State is the logic level.
const FIRMWARE_GPIO_BASE: u32 = 128;
const GET_GPIO_STATE: u32 = 0x0003_0041;
const SET_GPIO_STATE: u32 = 0x0003_8041;
// Raspberry Pi Linux hci_bcm.c::bcm_gpio_set_power settles after either
// transition, including shutdown, before allowing another operation.
const POWER_SETTLE_MS: u64 = 100;

/// Read a firmware-expander output. There is no write operation in the
/// public platform protocol.
pub fn gpio_level(mailbox: &mut impl Mailbox, offset: u32) -> Result<bool, Errno> {
    let mut reply = [0; 2];
    let count = mailbox.query(
        GET_GPIO_STATE,
        &[FIRMWARE_GPIO_BASE + offset, 0],
        &mut reply,
    )?;
    match (count, reply) {
        (2, [0, level @ 0..=1]) => Ok(level != 0),
        _ => Err(Errno::EPROTO),
    }
}

fn set_power(mailbox: &mut impl Mailbox, gpio: ShutdownGpio, enabled: bool) -> Result<(), Errno> {
    let level = gpio.level(enabled);
    let mut reply = [0; 2];
    if mailbox.query(
        SET_GPIO_STATE,
        &[FIRMWARE_GPIO_BASE + gpio.offset(), u32::from(level)],
        &mut reply,
    )? != 2
        || reply[0] != 0
    {
        return Err(Errno::EPROTO);
    }
    Ok(())
}

/// Recovery failure. No UART object is returned on either error.
#[derive(Debug, PartialEq, Eq)]
pub enum RecoveryError {
    /// Firmware rejected the operation or the readback did not agree.
    Mailbox(Errno),
    /// UART, deadline or controller identification failed.
    Controller(Error),
}

/// Recover a retired controller under exclusive mailbox and UART ownership.
/// The returned UART is at bootstrap speed, with signals masked and the
/// approved ROM identified. Firmware install and link setup start afresh.
pub fn recover_bluetooth<F>(
    gpio: ShutdownGpio,
    mailbox: &mut impl Mailbox,
    mut aux: Aux<F>,
    core_hz: u32,
    deadline_ms: u64,
    mut now_ms: impl FnMut() -> Result<u64, Error>,
    mut delay_ms: impl FnMut(u64) -> Result<(), Error>,
) -> Result<Aux<F>, RecoveryError>
where
    F: FnMut(usize, Option<u32>) -> Result<u32, Error>,
{
    use RecoveryError::{Controller, Mailbox};
    let mut clock = || {
        let now = now_ms()?;
        if now >= deadline_ms {
            return Err(Error::Timeout);
        }
        Ok(now)
    };
    aux.quiesce().map_err(Controller)?;
    for powered in [false, true] {
        if deadline_ms - clock().map_err(Controller)? <= POWER_SETTLE_MS {
            return Err(Controller(Error::Timeout));
        }
        set_power(mailbox, gpio, powered).map_err(Mailbox)?;
        let start = clock().map_err(Controller)?;
        if deadline_ms - start <= POWER_SETTLE_MS {
            return Err(Controller(Error::Timeout));
        }
        delay_ms(POWER_SETTLE_MS).map_err(Controller)?;
        if clock().map_err(Controller)?.saturating_sub(start) < POWER_SETTLE_MS {
            return Err(Controller(Error::Timeout));
        }
        // The firmware expander may still report the old value when SET
        // returns. Sample after settling, before the next transition.
        if gpio_level(mailbox, gpio.offset()).map_err(Mailbox)? != gpio.level(powered) {
            return Err(Mailbox(Errno::EIO));
        }
    }
    let result = (|| {
        aux.configure(core_hz, 115_200)?;
        let identity = probe_identity(&mut |command, event, timeout| {
            let end = deadline_ms.min(clock()?.saturating_add(u64::from(timeout)));
            aux.exchange(command, event, || {
                if clock()? >= end {
                    return Err(Error::Timeout);
                }
                Ok(())
            })
        })?;
        identity.patch.ok_or(Error::Identity)?;
        Ok(())
    })();
    if let Err(error) = result {
        aux.quiesce().map_err(Controller)?;
        return Err(Controller(error));
    }
    Ok(aux)
}

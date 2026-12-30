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
    let result = mailbox.query(
        SET_GPIO_STATE,
        &[FIRMWARE_GPIO_BASE + gpio.offset(), u32::from(level)],
        &mut reply,
    );
    match result {
        Ok(2) if reply[0] == 0 => return Ok(()),
        Err(Errno::EIO) => {}
        Err(e) => return Err(e),
        _ => return Err(Errno::EPROTO),
    }
    // A SET without a tag response can still have changed the line. Never
    // repeat it blindly. If necessary use the Pi expander direction-output
    // operation, retaining the existing polarity and termination settings.
    if gpio_level(mailbox, gpio.offset())? == level {
        return Ok(());
    }
    let pin = FIRMWARE_GPIO_BASE + gpio.offset();
    let mut config = [0; 5];
    if mailbox.query(0x0003_0043, &[pin, 0, 0, 0, 0], &mut config)? != 5
        || config[0] != 0
        || config[1..].iter().any(|&v| v > 1)
    {
        return Err(Errno::EPROTO);
    }
    let mut response = [0; 6];
    if mailbox.query(
        0x0003_8043,
        &[pin, 1, config[2], config[3], config[4], u32::from(level)],
        &mut response,
    )? != 6
        || response[0] != 0
    {
        return Err(Errno::EPROTO);
    }
    Ok(())
}

/// Recovery failure. No UART object is returned on either error.
#[derive(Debug, PartialEq, Eq)]
pub enum RecoveryError {
    /// Firmware could not be obtained or authenticated before enabling BT_ON.
    Firmware(Errno),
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
    use RecoveryError::Controller;
    aux.quiesce().map_err(Controller)?;
    cycle_power(gpio, mailbox, deadline_ms, &mut now_ms, &mut delay_ms)?;
    let mut clock = || {
        let now = now_ms()?;
        if now >= deadline_ms {
            return Err(Error::Timeout);
        }
        Ok(now)
    };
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

pub(crate) fn cycle_power(
    gpio: ShutdownGpio,
    mailbox: &mut impl Mailbox,
    deadline_ms: u64,
    mut now: impl FnMut() -> Result<u64, Error>,
    mut delay: impl FnMut(u64) -> Result<(), Error>,
) -> Result<(), RecoveryError> {
    use RecoveryError::Controller;
    for powered in [false, true] {
        if deadline_ms.saturating_sub(now().map_err(Controller)?) <= POWER_SETTLE_MS {
            return Err(Controller(Error::Timeout));
        }
        transition(mailbox, gpio, powered, deadline_ms, &mut now, &mut delay)?;
    }
    Ok(())
}

fn transition(
    mailbox: &mut impl Mailbox,
    gpio: ShutdownGpio,
    powered: bool,
    deadline_ms: u64,
    mut now: impl FnMut() -> Result<u64, Error>,
    mut delay: impl FnMut(u64) -> Result<(), Error>,
) -> Result<(), RecoveryError> {
    use RecoveryError::{Controller, Mailbox};
    // Even a broken time source must not prevent the shutdown write.
    set_power(mailbox, gpio, powered).map_err(Mailbox)?;
    let start = now().map_err(Controller)?;
    if deadline_ms.saturating_sub(start) <= POWER_SETTLE_MS {
        return Err(Controller(Error::Timeout));
    }
    delay(POWER_SETTLE_MS).map_err(Controller)?;
    let end = now().map_err(Controller)?;
    if end >= deadline_ms || end.saturating_sub(start) < POWER_SETTLE_MS {
        return Err(Controller(Error::Timeout));
    }
    if gpio_level(mailbox, gpio.offset()).map_err(Mailbox)? != gpio.level(powered) {
        return Err(Mailbox(Errno::EIO));
    }
    Ok(())
}

/// Run one verified controller session. The initial ROM is already powered;
/// every subsequent verification runs with BT_ON held inactive. Returning
/// the session result (even a terminal error) requires verified shutdown.
#[cfg(all(feature = "bluetooth-service", any(test, target_os = "none")))]
pub(crate) fn controller_epoch<M: Mailbox, P, T>(
    gpio: ShutdownGpio,
    mailbox: &mut M,
    restart: bool,
    verify: impl FnOnce(&mut M) -> Result<P, RecoveryError>,
    run: impl FnOnce(&mut M, P) -> Result<T, Error>,
    retire: impl FnOnce(),
    mut now: impl FnMut() -> Result<u64, Error>,
    mut delay: impl FnMut(u64) -> Result<(), Error>,
) -> Result<Result<T, Error>, RecoveryError> {
    let patch = verify(mailbox)?;
    let result = if restart {
        transition(mailbox, gpio, true, u64::MAX, &mut now, &mut delay)
    } else {
        Ok(())
    }
    .map(|()| run(mailbox, patch));
    retire();
    transition(mailbox, gpio, false, u64::MAX, now, delay)?;
    result
}

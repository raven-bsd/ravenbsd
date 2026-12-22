// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Read the radio package after root pivot, before acquiring the controller.
//! The caller lends a private, fixed budget. The returned object keeps the
//! verified bytes borrowed until the last transfer that depends on them.
extern crate alloc;

use alloc::format;
use raven_abi::errno::Errno;
use raven_ipc::protocol::MAX_TRANSFER;
use raven_pi4::{
    bluetooth::{Aux, Error as HciError, Patch, patch_for_board},
    firmware::{Package, UFS_DIRECTORY, Wifi},
    radio::wifi_firmware,
};
use raven_proto_fs::{O_NOFOLLOW, O_RDONLY, OpenFlags, S_IFREG, flags::O_NONBLOCK};
use raven_scheme::{Client, Kernel};

struct Reader<'a, K: Kernel, F> {
    client: &'a Client<K>,
    check: F,
}

impl<K: Kernel, F: FnMut() -> Result<(), Errno>> Reader<'_, K, F> {
    // Only the trusted selectors below supply names. Neither file contents
    // nor controller strings participate in path construction.
    fn take<'b>(
        &mut self,
        name: &str,
        space: &'b mut [u8],
    ) -> Result<(&'b [u8], &'b mut [u8]), Errno> {
        let path = format!("file:{UFS_DIRECTORY}/{name}");
        let flags = OpenFlags::from_linux(O_RDONLY | O_NOFOLLOW | O_NONBLOCK)
            .map_err(|error| error.errno())?;
        (self.check)()?;
        let file = self.client.open_flags(&path, flags)?;
        let result = (|| {
            (self.check)()?;
            let stat = self.client.fstat(file)?;
            if stat.uid != 0 || stat.gid != 0 || stat.mode != S_IFREG | 0o444 || stat.nlink != 1 {
                return Err(Errno::EACCES);
            }
            if stat.size == 0 {
                return Err(Errno::EBADMSG);
            }
            let size = usize::try_from(stat.size).map_err(|_| Errno::ENOBUFS)?;
            let data = space.get_mut(..size).ok_or(Errno::ENOBUFS)?;
            let mut cursor = 0;
            while cursor < size {
                (self.check)()?;
                let end = size.min(cursor.saturating_add(MAX_TRANSFER as usize));
                let n = self
                    .client
                    .read(file, cursor as u64, &mut data[cursor..end])?;
                if n == 0 || n > end - cursor {
                    return Err(Errno::EIO);
                }
                cursor += n;
            }
            (self.check)()?;
            if self.client.read(file, stat.size, &mut [0])? != 0 {
                return Err(Errno::EIO);
            }
            Ok(size)
        })();
        let closed = self.client.close(file);
        let size = result?;
        closed?;
        (self.check)()?;
        let (bytes, rest) = space.split_at_mut(size);
        Ok((bytes, rest))
    }

    fn inventory<'b>(&mut self, space: &'b mut [u8]) -> Result<(Package<'b>, &'b mut [u8]), Errno> {
        let (list, rest) = self.take("SHA256SUMS", space)?;
        Ok((Package::verify(list).ok_or(Errno::EBADMSG)?, rest))
    }
}

/// Read only the files matching the live ChipCommon ID and primary board
/// compatible. `check` enforces one deadline between synchronous requests.
pub fn wifi<'a>(
    client: &Client<impl Kernel>,
    chip: (u32, u8),
    board: &str,
    space: &'a mut [u8],
    check: impl FnMut() -> Result<(), Errno>,
) -> Result<Wifi<'a>, Errno> {
    let names = wifi_firmware(chip.0, chip.1, board).ok_or(Errno::ENODEV)?;
    let mut reader = Reader { client, check };
    let (package, space) = reader.inventory(space)?;
    let (code, space) = reader.take(&format!("wifi/{}", names.code), space)?;
    let (nvram, space) = reader.take(&format!("wifi/{}", names.nvram), space)?;
    let (clm, _) = reader.take(&format!("wifi/{}", names.clm), space)?;
    let verified = package
        .wifi(chip, board, code, nvram, clm)
        .map_err(|_| Errno::EBADMSG)?;
    (reader.check)()?;
    Ok(verified)
}

/// Authenticate the board patch before H4. `Patch::install` separately
/// verifies the controller identity on the same UART used for transfer.
pub fn bluetooth<'a>(
    client: &Client<impl Kernel>,
    board: &str,
    space: &'a mut [u8],
    check: impl FnMut() -> Result<(), Errno>,
) -> Result<Patch<'a>, Errno> {
    let name = patch_for_board(board).ok_or(Errno::ENODEV)?;
    let mut reader = Reader { client, check };
    let (package, space) = reader.inventory(space)?;
    let (bytes, _) = reader.take(&format!("bluetooth/{name}"), space)?;
    let verified = package
        .bluetooth(board, bytes)
        .map_err(|_| Errno::EBADMSG)?;
    (reader.check)()?;
    Ok(verified)
}

/// Only a pre-install failure leaves the controller untouched by this host.
#[derive(Debug, PartialEq, Eq)]
pub enum BluetoothStartError {
    /// File, identity selection, deadline or exclusive transport acquisition failed.
    BeforeInstall(Errno),
    /// The UART may contain a partial frame or the controller may be in
    /// download mode. The platform owner must recover it before reuse.
    RecoveryRequired(HciError),
}

/// Authenticate the mounted HCD before taking an exclusive, configured
/// mini-UART. The platform owner supplies a monotonic millisecond clock,
/// an absolute deadline, and a delay that waits at least the requested time.
/// Acquisition must leave the device unchanged on error. The transport is
/// returned only after the final HCI reset completes.
pub fn start_bluetooth<F>(
    client: &Client<impl Kernel>,
    board: &str,
    space: &mut [u8],
    deadline_ms: u64,
    now_ms: impl Fn() -> Result<u64, Errno>,
    delay_ms: impl FnMut(u32) -> Result<(), HciError>,
    acquire: impl FnOnce() -> Result<Aux<F>, Errno>,
) -> Result<Aux<F>, BluetoothStartError>
where
    F: FnMut(usize, Option<u32>) -> Result<u32, HciError>,
{
    use BluetoothStartError::{BeforeInstall, RecoveryRequired};
    let remaining = || {
        let left = deadline_ms.saturating_sub(now_ms()?);
        if left == 0 {
            return Err(Errno::ETIMEDOUT);
        }
        Ok(u32::try_from(left).unwrap_or(u32::MAX))
    };
    let patch =
        bluetooth(client, board, space, || remaining().map(|_| ())).map_err(BeforeInstall)?;
    let mut uart = acquire().map_err(BeforeInstall)?;
    let clock = || now_ms().map_err(|_| HciError::Transport);
    install_bluetooth(patch, deadline_ms, clock, delay_ms, |frame, reply, left| {
        let end = clock()?.saturating_add(u64::from(left)).min(deadline_ms);
        uart.exchange(frame, reply, || {
            if clock()? < end {
                Ok(())
            } else {
                Err(HciError::Timeout)
            }
        })
    })
    .map_err(RecoveryRequired)?;
    Ok(uart)
}

pub(crate) fn install_bluetooth(
    patch: Patch<'_>,
    deadline_ms: u64,
    clock: impl Fn() -> Result<u64, HciError>,
    mut delay_ms: impl FnMut(u32) -> Result<(), HciError>,
    mut exchange: impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, HciError>,
) -> Result<(), HciError> {
    patch.install(
        &mut exchange,
        || Ok(u32::try_from(deadline_ms.saturating_sub(clock()?)).unwrap_or(u32::MAX)),
        |ms| {
            let start = clock()?;
            delay_ms(ms)?;
            if clock()?.saturating_sub(start) < u64::from(ms) {
                return Err(HciError::Transport);
            }
            Ok(())
        },
    )
}

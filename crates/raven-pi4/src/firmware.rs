// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Verify the UFS package at point of use. Keep immutable private input
//! buffers for the lifetime of the operation; never reopen a verified path.
//! Each radio needs only its own files and the common checksum list.
use crate::{bcdc, bluetooth, radio, sdio};
use sha2::{Digest, Sha256};

/// Installation directory on the pivoted, persistent radio root.
pub const UFS_DIRECTORY: &str = "/usr/lib/firmware/cypress";

/// Reviewed package in the source tree, shared by build and provenance checks.
pub const SOURCE_DIRECTORY: &str = "proprietary/firmware/cypress";

/// Trust anchor for proprietary/firmware/cypress/SHA256SUMS. The image
/// builder and both runtime consumers verify exactly the same inventory.
const INVENTORY: &str = "ce3bbd959ee3633d35c20c871e47c7f82bea2f7c1803110bba09463c913948ab";

fn matches_digest(expected: &str, data: &[u8]) -> bool {
    let digest = Sha256::digest(data);
    expected.len() == digest.len() * 2
        && expected.is_ascii()
        && digest
            .iter()
            .enumerate()
            .all(|(i, byte)| u8::from_str_radix(&expected[2 * i..2 * i + 2], 16) == Ok(*byte))
}

/// An authenticated, immutable checksum list. Paths in it are never opened.
pub struct Package<'a>(&'a str);

impl<'a> Package<'a> {
    /// Reject a replaced list even if it matches all the files on disk.
    pub fn verify(list: &'a [u8]) -> Option<Self> {
        if !matches_digest(INVENTORY, list) {
            return None;
        }
        Some(Self(core::str::from_utf8(list).ok()?))
    }

    fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.lines().filter_map(|line| line.split_once("  "))
    }

    /// Compare a sorted directory listing (excluding SHA256SUMS) with the
    /// authenticated inventory. Only caller-supplied paths reach the reader.
    pub fn verify_files<'b, B: AsRef<[u8]>, E>(
        &self,
        files: impl IntoIterator<Item = &'b str>,
        mut read: impl FnMut(&'b str) -> Result<B, E>,
    ) -> Result<bool, E> {
        let mut entries = self.entries();
        for name in files {
            let Some((hash, path)) = entries.next() else {
                return Ok(false);
            };
            if name != path || !matches_digest(hash, read(name)?.as_ref()) {
                return Ok(false);
            }
        }
        Ok(entries.next().is_none())
    }

    fn matches(&self, dir: &str, name: &str, data: &[u8]) -> bool {
        self.entries().any(|(hash, path)| {
            path.split_once('/') == Some((dir, name)) && matches_digest(hash, data)
        })
    }

    pub(crate) fn pair_matches(
        &self,
        files: &radio::WifiFirmware,
        code: &[u8],
        nvram: &[u8],
    ) -> bool {
        self.matches("wifi", files.code, code) && self.matches("wifi", files.nvram, nvram)
    }

    /// Check the live ChipCommon identity, primary DT compatible and all
    /// three Wi-Fi files before the first backplane transfer.
    pub fn wifi<'b>(
        &self,
        chip: (u32, u8),
        board: &str,
        code: &'b [u8],
        nvram: &'b [u8],
        clm: &'b [u8],
    ) -> Result<Wifi<'b>, sdio::Error> {
        let files = radio::wifi_firmware(chip.0, chip.1, board).ok_or(sdio::Error::Firmware)?;
        if !self.matches("wifi", files.clm, clm) || !self.pair_matches(&files, code, nvram) {
            return Err(sdio::Error::Firmware);
        }
        Ok(Wifi {
            chip,
            code,
            nvram,
            clm,
        })
    }

    /// Authenticate and parse the patch before UART traffic. Live version
    /// and Local Name are checked on the same transport used for the upload.
    pub fn bluetooth<'b>(
        &self,
        board: &str,
        patch: &'b [u8],
    ) -> Result<bluetooth::Patch<'b>, bluetooth::Error> {
        let name = bluetooth::patch_for_board(board).ok_or(bluetooth::Error::Firmware)?;
        if !self.matches("bluetooth", name, patch) {
            return Err(bluetooth::Error::Firmware);
        }
        bluetooth::Patch::parse(patch)
    }
}

/// The executable, board data and CLM from a single approved release.
pub struct Wifi<'a> {
    chip: (u32, u8),
    code: &'a [u8],
    nvram: &'a [u8],
    clm: &'a [u8],
}

impl<'a> Wifi<'a> {
    /// Discover the authenticated chip again on the exclusive SDIO bus,
    /// halt CR4 and stage into its reported TCM. Return the SDIOD register
    /// base for mailbox setup. The owner must recover after a failed reset
    /// or upload. No CPU release, scan or transmit occurs here.
    pub fn stage_on_bus(
        self,
        check: impl FnMut() -> Result<(), sdio::Error>,
        delay_us: impl FnMut(u32) -> Result<(), sdio::Error>,
        backplane: impl FnMut(u32, bool, &mut [u8]) -> Result<(), sdio::Error>,
    ) -> Result<(Staged<'a>, u32), sdio::Error> {
        self.prepare(check, delay_us, backplane)
            .map(|(staged, cores)| (staged, cores.sdio.base))
    }

    pub(crate) fn prepare(
        self,
        mut check: impl FnMut() -> Result<(), sdio::Error>,
        delay_us: impl FnMut(u32) -> Result<(), sdio::Error>,
        mut backplane: impl FnMut(u32, bool, &mut [u8]) -> Result<(), sdio::Error>,
    ) -> Result<(Staged<'a>, crate::chip::Cores), sdio::Error> {
        let mut reg = |addr, write: Option<u32>| {
            check()?;
            let mut bytes = write.unwrap_or_default().to_le_bytes();
            backplane(addr, write.is_some(), &mut bytes)?;
            check()?;
            Ok(u32::from_le_bytes(bytes))
        };
        let cores = crate::chip::discover(self.chip, |addr| reg(addr, None))?;
        let ram = cores
            .passive(reg, delay_us)
            .map_err(|_| sdio::Error::RecoveryRequired)?;
        let staged = self
            .stage(ram, check, backplane)
            .map_err(|_| sdio::Error::RecoveryRequired)?;
        Ok((staged, cores))
    }

    /// Host RAM fixtures have no controller or enumeration ROM.
    #[cfg(not(any(target_os = "none", target_os = "ravenbsd")))]
    pub fn download(
        self,
        ram_bytes: u32,
        check: impl FnMut() -> Result<(), sdio::Error>,
        backplane: impl FnMut(u32, bool, &mut [u8]) -> Result<(), sdio::Error>,
    ) -> Result<Staged<'a>, sdio::Error> {
        self.stage(ram_bytes, check, backplane)
    }

    /// Stage while the device CPU is held in reset. `check` enforces the
    /// caller's absolute deadline; bound each transport operation by it too.
    fn stage(
        self,
        ram_bytes: u32,
        mut check: impl FnMut() -> Result<(), sdio::Error>,
        mut backplane: impl FnMut(u32, bool, &mut [u8]) -> Result<(), sdio::Error>,
    ) -> Result<Staged<'a>, sdio::Error> {
        let vector = sdio::stage(ram_bytes, self.code, self.nvram, |addr, write, data| {
            check()?;
            backplane(addr, write, data)?;
            check()
        })?;
        Ok(Staged {
            vector,
            clm: self.clm,
        })
    }
}

/// Readback succeeded. The owner still controls CPU release and mailbox
/// readiness; no caller can replace the CLM between staging and use.
pub struct Staged<'a> {
    vector: u32,
    clm: &'a [u8],
}
impl Staged<'_> {
    /// Verified reset vector.
    pub fn vector(&self) -> u32 {
        self.vector
    }

    /// Send only this release's CLM after mailbox readiness. Failure consumes
    /// the attempt; the host must recover the device before starting over.
    pub fn load_clm(
        self,
        control: &mut bcdc::Control,
        scratch: &mut [u8],
        mut check: impl FnMut() -> Result<(), sdio::Error>,
        mut exchange: impl FnMut(&mut [u8], usize) -> Result<usize, sdio::Error>,
    ) -> Result<(), sdio::Error> {
        control.load_clm(self.clm, scratch, |data, n| {
            check()?;
            let size = exchange(data, n)?;
            check()?;
            Ok(size)
        })
    }
}

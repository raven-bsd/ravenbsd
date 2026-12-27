// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! RavenBSD `block:` block-device server.
//!
//! Two backends: the K14 deterministic RAM image loaded from `initfs:/etc/blockd.img`, and a
//! remote device behind a driver's `disk:` scheme (`BLOCKD_DISK=disk:0`).  In both cases the GPT
//! is scanned before clients are accepted; the remote path reads only the metadata sectors it
//! validates, never a fixed prefix or the whole disk.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(any(target_os = "none", test))]
mod device;
#[cfg(any(target_os = "none", test))]
mod handler;
#[cfg(any(target_os = "none", test))]
mod remote;
#[cfg(target_os = "none")]
mod trace;

#[cfg(target_os = "none")]
mod program {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use raven_proto_block::{Gpt, GptError, MAX_PARTITIONS, PartitionRecord, gpt};
    use raven_rt::entry;
    use raven_scheme::{Client, Server};

    use crate::device::{Device, RamDisk};
    use crate::handler::{BlockHandler, partition_record};
    use crate::remote::RemoteDisk;

    entry!(main);

    /// S11 `Opcode::Open` wire value.
    const OPEN_OPCODE: u16 = 1;
    /// Largest image the RAM backend will load.
    const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
    /// Default image when the service manifest does not override it.
    const DEFAULT_IMAGE: &str = "initfs:/etc/blockd.img";

    fn main(args: raven_rt::Args) -> i32 {
        let result = match args.env_get("BLOCKD_DISK") {
            Some(path) if !path.is_empty() => run_remote(path),
            _ => run_image(args.env_get("BLOCKD_IMAGE").unwrap_or(DEFAULT_IMAGE)),
        };
        match result {
            Ok(()) => 0,
            Err(message) => {
                raven_rt::console_eprintln!("blockd: {message}");
                1
            }
        }
    }

    fn run_image(path: &str) -> Result<(), String> {
        let image = load_image(path)?;
        let gpt = gpt::scan(&image).map_err(|error| format!("gpt: {}", error_name(error)))?;
        let records = partition_records(&gpt)?;
        report(&gpt, &records);
        let disk = RamDisk::new(image, false)
            .map_err(|error| format!("ram disk: {}", error.description()))?;
        let handler = BlockHandler::new(disk, records)
            .map_err(|error| format!("handler: {}", error.description()))?;
        serve(handler)
    }

    fn run_remote(path: &str) -> Result<(), String> {
        let mut disk = open_remote(path)?;
        let info = disk.info();
        raven_rt::console_println!(
            "blockd: remote disk={path} sectors={} ro={}",
            info.sectors,
            info.read_only
        );
        let (gpt, read_sectors) = {
            let mut source = DeviceSource {
                disk: &mut disk,
                sectors: info.sectors,
                read_sectors: 0,
            };
            let gpt = gpt::scan_device(&mut source)
                .map_err(|error| format!("gpt: {}", error_name(error)))?;
            (gpt, source.read_sectors)
        };
        raven_rt::console_println!("blockd: gpt read sectors={read_sectors}");
        let records = partition_records(&gpt)?;
        report(&gpt, &records);
        let handler = BlockHandler::new(disk, records)
            .map_err(|error| format!("handler: {}", error.description()))?;
        serve(handler)
    }

    /// Bounded sector reader over the driver's `disk:` scheme.
    struct DeviceSource<'a> {
        disk: &'a mut RemoteDisk,
        sectors: u64,
        read_sectors: u64,
    }

    impl gpt::SectorSource for DeviceSource<'_> {
        fn total_sectors(&self) -> u64 {
            self.sectors
        }

        fn read_sectors(&mut self, lba: u64, buffer: &mut [u8]) -> Result<(), GptError> {
            self.disk.read_sectors(lba, buffer).map_err(|error| {
                raven_rt::console_eprintln!("blockd: gpt read {lba}: {}", error.description());
                GptError::Io
            })?;
            let count = (buffer.len() / gpt::GPT_SECTOR) as u64;
            self.read_sectors = self.read_sectors.saturating_add(count);
            Ok(())
        }
    }

    /// Open the driver scheme, waiting for it to appear.
    ///
    /// The driver is launched asynchronously by `devd` and registers `disk:` after its own start-up
    /// work, so `blockd` polls for up to five minutes instead of failing the first attempt.
    fn open_remote(path: &str) -> Result<RemoteDisk, String> {
        let mut attempts = 0u32;
        loop {
            match RemoteDisk::open(path) {
                Ok(disk) => return Ok(disk),
                Err(error) => {
                    if attempts == 0 {
                        raven_rt::console_println!(
                            "blockd: waiting for {path}: {}",
                            error.description()
                        );
                    }
                    attempts = attempts.saturating_add(1);
                    if attempts.is_multiple_of(50) {
                        raven_rt::console_println!(
                            "blockd: still waiting for {path} after {attempts}: {}",
                            error.description()
                        );
                    }
                    if attempts >= 3000 {
                        return Err(format!("open {path}: {}", error.description()));
                    }
                    let _ = raven_rt::nanosleep(100_000_000);
                }
            }
        }
    }

    fn partition_records(gpt: &Gpt) -> Result<Vec<PartitionRecord>, String> {
        if gpt.partitions.len() > MAX_PARTITIONS {
            return Err(format!(
                "gpt: {} partitions exceed the protocol limit {}",
                gpt.partitions.len(),
                MAX_PARTITIONS
            ));
        }
        Ok(gpt.partitions.iter().map(partition_record).collect())
    }

    fn report(gpt: &Gpt, records: &[PartitionRecord]) {
        if let Some(lba) = gpt.noncanonical_backup_lba {
            raven_rt::console_println!(
                "blockd: gpt backup at image LBA {lba} before device end; using verified image layout"
            );
        }
        raven_rt::console_println!("blockd: gpt ok partitions={}", records.len());
        for partition in &gpt.partitions {
            raven_rt::console_println!(
                "blockd: part {} {} {}..{}",
                partition.index,
                partition.name,
                partition.start_lba,
                partition.last_lba
            );
        }
    }

    fn serve<D: Device>(mut handler: BlockHandler<D>) -> Result<(), String> {
        let mut server = match Server::register("block") {
            Ok(server) => server,
            Err(error) => return Err(error.description().to_string()),
        };
        log_started("blockd");
        let mut probe = crate::trace::Probe::io();
        loop {
            let Some(packet) = server.poll(None) else {
                continue;
            };
            probe.record(packet.packet.trace_id, packet.packet.opcode);
            if packet.packet.opcode == OPEN_OPCODE
                && let Ok(path) = core::str::from_utf8(packet.packet.path_bytes())
            {
                handler.expect_open(packet.packet.file_id, path);
            }
            let _ = server.dispatch(packet, &mut handler);
        }
    }

    fn load_image(path: &str) -> Result<Vec<u8>, String> {
        let client = Client::new();
        let handle = client
            .open(path, 1)
            .map_err(|error| format!("open {path}: {}", error.description()))?;
        let mut data = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = match client.read(handle, 0, &mut buffer) {
                Ok(read) => read,
                Err(error) => {
                    let _ = client.close(handle);
                    return Err(format!("read {path}: {}", error.description()));
                }
            };
            if read == 0 {
                break;
            }
            let next = data
                .len()
                .checked_add(read)
                .ok_or_else(|| format!("read {path}: size overflow"))?;
            if next > MAX_IMAGE_BYTES {
                let _ = client.close(handle);
                return Err(format!(
                    "read {path}: image exceeds {MAX_IMAGE_BYTES} bytes"
                ));
            }
            data.extend_from_slice(&buffer[..read]);
        }
        let _ = client.close(handle);
        if data.is_empty() {
            return Err(format!("read {path}: empty image"));
        }
        Ok(data)
    }

    fn error_name(error: GptError) -> String {
        match error {
            GptError::TooShort => "too short".to_string(),
            GptError::NoProtectiveMbr => "no protective MBR".to_string(),
            GptError::BadHeader => "bad header".to_string(),
            GptError::BadHeaderCrc => "bad header CRC".to_string(),
            GptError::BadEntryCrc => "bad entry CRC".to_string(),
            GptError::BadEntry => "bad entry".to_string(),
            GptError::BadName => "bad name".to_string(),
            GptError::BackupMismatch => "backup mismatch".to_string(),
            GptError::Io => "i/o error".to_string(),
        }
    }

    fn log_started(name: &str) {
        let client = Client::new();
        let path = format!("log:{name}");
        if let Ok(handle) = client.open(&path, 2) {
            let _ = client.write(handle, 0, b"started\n");
            let _ = client.close(handle);
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S798 aarch64 block-handle cache fixture.
//!
//! `driver` serves a deterministic `disk:` scheme over an in-memory GPT and counts the
//! read/write opens it receives; the client reads 4 KiB through the product `blockd` (`block:0`),
//! restarts and stops/starts the driver through `svc:`, and checks that the cached handle is
//! reused (one driver read open per driver generation), that a stopped driver produces the
//! stale-handle error, and that the reacquired handle reads the replacement generation's data.
//!
//! The fixture exists because a real virtio-blk driver does not expose its open count on the
//! serial console; the product `blockd` is the code under test and is unmodified.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec;
    use alloc::vec::Vec;

    use raven_abi::errno::Errno;
    use raven_proto_block::gpt::crc32;
    use raven_proto_block::{
        BlockInfo, INFO_LEN, MAX_SECTORS, Op, REPLY_HEADER_LEN, REQUEST_HEADER_LEN, Request,
        SECTOR_SIZE, decode_reply, encode_reply, write_reply_header,
    };
    use raven_proto_fs::OpenFlags;
    use raven_proto_svc::Op as SvcOp;
    use raven_rt::entry;
    use raven_scheme::service::{service_generation, service_running};
    use raven_scheme::{Client, Ctx, Handler, HandlerResult, OpenTable, Opened, Server};

    entry!(main);

    /// Wire open flags.
    const OPEN_READ: u32 = 1;
    const OPEN_READ_WRITE: u32 = 3;
    /// The service that publishes the `disk:` scheme.
    const DISK_SERVICE: &str = "s798disk";
    /// The driver path the product blockd opens.
    const DEVICE_PATH: &str = "0";
    /// The deterministic disk has exactly the K14 geometry.
    const TOTAL_SECTORS: u64 = 2048;
    /// First and last sector of the pattern partition.
    const PARTITION_FIRST: u64 = 34;
    const PARTITION_LAST: u64 = 200;
    /// Sectors in one 4 KiB read.
    const READ_SECTORS: u32 = 8;
    /// Reads in the healthy phase.
    const READS: u32 = 100;
    /// Base byte of the per-generation pattern.
    const PATTERN_BASE: u8 = 0x40;

    // Deterministic GPT layout copied from the existing K14 mkdisk fixture (same project,
    // BSD-3-Clause): two Linux-data partitions, primary and backup headers and arrays.
    const HEADER_SIZE: usize = 92;
    const ENTRY_COUNT: u32 = 128;
    const ENTRY_SIZE: usize = 128;
    const PRIMARY_ENTRIES: u64 = 2;
    const FIRST_USABLE: u64 = 34;
    const LAST_USABLE: u64 = 2014;
    const BACKUP_ENTRIES: u64 = 2015;
    const BACKUP_HEADER: u64 = 2047;
    const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";
    const GPT_REVISION: u32 = 0x0001_0000;
    const LINUX_DATA_GUID: [u8; 16] = [
        0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d,
        0xe4,
    ];
    const DISK_GUID: [u8; 16] = [
        0x11, 0x11, 0x11, 0x11, 0x22, 0x22, 0x33, 0x33, 0x44, 0x44, 0x55, 0x55, 0x55, 0x55, 0x55,
        0x55,
    ];
    const FIRST_GUID: [u8; 16] = [
        0xaa, 0xaa, 0xaa, 0xaa, 0xbb, 0xbb, 0xcc, 0xcc, 0xdd, 0xdd, 0xee, 0xee, 0xee, 0xee, 0xee,
        0xee,
    ];
    const SECOND_GUID: [u8; 16] = [
        0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x11, 0x11, 0x22, 0x22, 0x33, 0x33, 0x33, 0x33, 0x33,
        0x33,
    ];

    fn main(args: raven_rt::Args) -> i32 {
        match args.get(0) {
            Some("driver") => {
                driver();
                0
            }
            Some("client") => match client() {
                Ok(()) => {
                    raven_rt::println!("s798: done");
                    0
                }
                Err(message) => {
                    raven_rt::eprintln!("s798: fail: {message}");
                    1
                }
            },
            _ => {
                raven_rt::eprintln!("s798: expected driver or client");
                2
            }
        }
    }

    /// The per-generation fill byte.
    fn pattern(generation: u64) -> u8 {
        PATTERN_BASE.wrapping_add(generation as u8)
    }

    /// Build the deterministic GPT image and fill the pattern partition for `generation`.
    fn disk_image(generation: u64) -> Vec<u8> {
        let mut disk = vec![0u8; TOTAL_SECTORS as usize * SECTOR_SIZE as usize];
        write_mbr(&mut disk);
        let mut entries = vec![0u8; ENTRY_COUNT as usize * ENTRY_SIZE];
        write_entry(
            &mut entries,
            0,
            LINUX_DATA_GUID,
            FIRST_GUID,
            PARTITION_FIRST,
            100,
            "first",
        );
        write_entry(
            &mut entries,
            1,
            LINUX_DATA_GUID,
            SECOND_GUID,
            101,
            PARTITION_LAST,
            "second",
        );
        let array = entries.len();
        let primary = PRIMARY_ENTRIES as usize * SECTOR_SIZE as usize;
        disk[primary..primary + array].copy_from_slice(&entries);
        let backup = BACKUP_ENTRIES as usize * SECTOR_SIZE as usize;
        disk[backup..backup + array].copy_from_slice(&entries);
        write_header(&mut disk, 1, BACKUP_HEADER, PRIMARY_ENTRIES);
        write_header(&mut disk, BACKUP_HEADER, 1, BACKUP_ENTRIES);
        let fill = pattern(generation);
        let start = PARTITION_FIRST as usize * SECTOR_SIZE as usize;
        let end = (PARTITION_LAST as usize + 1) * SECTOR_SIZE as usize;
        disk[start..end].fill(fill);
        disk
    }

    fn write_mbr(disk: &mut [u8]) {
        let entry = 446;
        disk[entry + 4] = 0xee;
        disk[entry + 8..entry + 12].copy_from_slice(&1u32.to_le_bytes());
        disk[entry + 12..entry + 16].copy_from_slice(&((TOTAL_SECTORS - 1) as u32).to_le_bytes());
        disk[510] = 0x55;
        disk[511] = 0xaa;
    }

    fn write_entry(
        array: &mut [u8],
        index: usize,
        type_guid: [u8; 16],
        unique_guid: [u8; 16],
        first: u64,
        last: u64,
        name: &str,
    ) {
        let offset = index * ENTRY_SIZE;
        array[offset..offset + 16].copy_from_slice(&type_guid);
        array[offset + 16..offset + 32].copy_from_slice(&unique_guid);
        array[offset + 32..offset + 40].copy_from_slice(&first.to_le_bytes());
        array[offset + 40..offset + 48].copy_from_slice(&last.to_le_bytes());
        for (slot, unit) in array[offset + 56..offset + 128]
            .chunks_exact_mut(2)
            .zip(name.encode_utf16())
        {
            slot.copy_from_slice(&unit.to_le_bytes());
        }
    }

    fn write_header(disk: &mut [u8], current: u64, backup: u64, entries_lba: u64) {
        let offset = current as usize * SECTOR_SIZE as usize;
        let array_offset = entries_lba as usize * SECTOR_SIZE as usize;
        let entries_crc =
            crc32(&disk[array_offset..array_offset + ENTRY_COUNT as usize * ENTRY_SIZE]);
        let header = &mut disk[offset..offset + SECTOR_SIZE as usize];
        header[..8].copy_from_slice(GPT_SIGNATURE);
        header[8..12].copy_from_slice(&GPT_REVISION.to_le_bytes());
        header[12..16].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        header[24..32].copy_from_slice(&current.to_le_bytes());
        header[32..40].copy_from_slice(&backup.to_le_bytes());
        header[40..48].copy_from_slice(&FIRST_USABLE.to_le_bytes());
        header[48..56].copy_from_slice(&LAST_USABLE.to_le_bytes());
        header[56..72].copy_from_slice(&DISK_GUID);
        header[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        header[80..84].copy_from_slice(&ENTRY_COUNT.to_le_bytes());
        header[84..88].copy_from_slice(&(ENTRY_SIZE as u32).to_le_bytes());
        header[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let checksum = crc32(&header[..HEADER_SIZE]);
        header[16..20].copy_from_slice(&checksum.to_le_bytes());
    }

    /// The `disk:` handler over the in-memory image.
    struct DiskHandler {
        disk: Vec<u8>,
        info: BlockInfo,
        generation: u64,
        opens: OpenTable<()>,
        pending: Option<(u64, String)>,
        read_opens: u32,
        write_opens: u32,
    }

    impl DiskHandler {
        fn new(generation: u64) -> Self {
            Self {
                disk: disk_image(generation),
                info: BlockInfo {
                    sector_size: SECTOR_SIZE,
                    read_only: 0,
                    sectors: TOTAL_SECTORS,
                    reserved: 0,
                },
                generation,
                opens: OpenTable::new(),
                pending: None,
                read_opens: 0,
                write_opens: 0,
            }
        }

        fn reply_ok(&self, response: &mut [u8]) -> HandlerResult<usize> {
            encode_reply(response, 0, &[]).map_err(|_| Errno::EPROTO.into())
        }

        fn reply_error(&self, response: &mut [u8], error: Errno) -> HandlerResult<usize> {
            encode_reply(response, -i32::from(error.0), &[]).map_err(|_| Errno::EPROTO.into())
        }
    }

    impl Handler for DiskHandler {
        fn open_with(
            &mut self,
            path: &str,
            flags: OpenFlags,
            _mode: u32,
            _ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            let Some((file_id, expected)) = self.pending.take() else {
                return Err(Errno::EINVAL.into());
            };
            if expected != path || (!path.is_empty() && path != DEVICE_PATH) {
                return Err(Errno::ENOENT.into());
            }
            if !matches!(
                flags,
                OpenFlags::READ | OpenFlags::WRITE | OpenFlags::READ_WRITE
            ) {
                return Err(Errno::EINVAL.into());
            }
            if self.opens.len() >= 16 {
                return Err(Errno::EMFILE.into());
            }
            // The svcd readiness probe opens the scheme root (`disk:`); count only the
            // product's device open (`disk:0`), which is the handle-cache measurement.
            if path == DEVICE_PATH {
                if flags.writable() {
                    self.write_opens = self.write_opens.saturating_add(1);
                } else {
                    self.read_opens = self.read_opens.saturating_add(1);
                }
                raven_rt::println!(
                    "s798: driver open gen={} read={} write={}",
                    self.generation,
                    self.read_opens,
                    self.write_opens
                );
            }
            self.opens.insert_with_id(file_id, (), flags)?;
            Ok(Opened::File(file_id))
        }

        fn close(&mut self, file: u64) -> HandlerResult<()> {
            self.opens.close(file)?;
            Ok(())
        }

        fn call(&mut self, file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
            let flags = self.opens.get(file).ok_or(Errno::EBADF)?.flags;
            let decoded = match Request::decode(request) {
                Ok(decoded) => decoded,
                Err(_) => return self.reply_error(response, Errno::EINVAL),
            };
            match decoded.op {
                Op::Info => {
                    let mut payload = [0u8; INFO_LEN];
                    self.info.encode(&mut payload).map_err(|_| Errno::EPROTO)?;
                    encode_reply(response, 0, &payload).map_err(|_| Errno::EPROTO.into())
                }
                Op::Read => {
                    // MUTATION (red commit): model the pre-K665 per-transaction open so the
                    // owned aarch64 cell fails before the fixture reaches its final form.
                    self.read_opens = self.read_opens.saturating_add(1);
                    if !flags.readable() {
                        return self.reply_error(response, Errno::EBADF);
                    }
                    if decoded.count == 0 || decoded.count > MAX_SECTORS {
                        return self.reply_error(response, Errno::EINVAL);
                    }
                    let end = decoded
                        .sector
                        .checked_add(u64::from(decoded.count))
                        .ok_or(Errno::EINVAL)?;
                    if end > self.info.sectors {
                        return self.reply_error(response, Errno::EINVAL);
                    }
                    let bytes = decoded.count as usize * SECTOR_SIZE as usize;
                    let total = REPLY_HEADER_LEN + bytes;
                    if response.len() < total {
                        return self.reply_error(response, Errno::EINVAL);
                    }
                    let start = decoded.sector as usize * SECTOR_SIZE as usize;
                    response[REPLY_HEADER_LEN..total]
                        .copy_from_slice(&self.disk[start..start + bytes]);
                    write_reply_header(response, 0, bytes).map_err(|_| Errno::EPROTO)?;
                    Ok(total)
                }
                Op::Write => self.reply_error(response, Errno::EROFS),
                Op::Flush => {
                    raven_rt::println!(
                        "s798: driver opens gen={} read={} write={}",
                        self.generation,
                        self.read_opens,
                        self.write_opens
                    );
                    self.reply_ok(response)
                }
                Op::List => self.reply_error(response, Errno::EINVAL),
            }
        }
    }

    fn driver() {
        let generation = match service_generation(&Client::new(), DISK_SERVICE) {
            Ok(generation) => generation,
            Err(error) => {
                raven_rt::eprintln!(
                    "s798: driver generation unavailable: {}",
                    error.description()
                );
                1
            }
        };
        raven_rt::println!("s798: driver generation gen={generation}");
        let mut handler = DiskHandler::new(generation);
        let mut server = match Server::register("disk") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::eprintln!("s798: driver register: {}", error.description());
                return;
            }
        };
        raven_rt::println!("s798: driver serving");
        loop {
            let Some(packet) = server.poll(None) else {
                continue;
            };
            if packet.packet.opcode == 1
                && let Ok(path) = core::str::from_utf8(packet.packet.path_bytes())
            {
                handler.pending = Some((packet.packet.file_id, path.to_string()));
            }
            let _ = server.dispatch(packet, &mut handler);
        }
    }

    fn client() -> Result<(), String> {
        let client = Client::new();
        let first = wait_generation(&client, 0)?;
        let block = open_retry(&client, "block:0")?;
        let mut buffer = vec![0u8; READ_SECTORS as usize * SECTOR_SIZE as usize];

        for _ in 0..READS {
            read_block(&client, block, &mut buffer)
                .map_err(|error| format!("read: {}", error.description()))?;
            check_pattern(&buffer, first)?;
        }
        raven_rt::println!(
            "s798: phase=1 reads={READS} bytes={} gen={first} ok",
            buffer.len()
        );
        flush_block(&client, block)?;
        raven_rt::println!("s798: phase=1 flushed");

        control(&client, SvcOp::Restart)?;
        let second = wait_generation(&client, first)?;
        raven_rt::println!("s798: restarted gen={second}");
        read_block(&client, block, &mut buffer)
            .map_err(|error| format!("read: {}", error.description()))?;
        check_pattern(&buffer, second)?;
        raven_rt::println!("s798: phase=2 read gen={second} ok");
        flush_block(&client, block)?;
        raven_rt::println!("s798: phase=2 flushed");

        control(&client, SvcOp::Stop)?;
        wait_stopped(&client)?;
        raven_rt::println!("s798: stopped");
        match read_block(&client, block, &mut buffer) {
            Err(error) => raven_rt::println!("s798: stale error={}", error.0),
            Ok(()) => return Err("a stale driver handle served a read".to_string()),
        }

        control(&client, SvcOp::Start)?;
        let third = wait_generation(&client, second)?;
        raven_rt::println!("s798: started gen={third}");
        read_block(&client, block, &mut buffer)
            .map_err(|error| format!("read: {}", error.description()))?;
        check_pattern(&buffer, third)?;
        raven_rt::println!("s798: phase=3 read gen={third} ok");
        flush_block(&client, block)?;
        raven_rt::println!("s798: phase=3 flushed");

        let _ = client.close(block);
        Ok(())
    }

    fn check_pattern(buffer: &[u8], generation: u64) -> Result<(), String> {
        let expected = pattern(generation);
        if let Some((index, byte)) = buffer
            .iter()
            .enumerate()
            .find(|(_, byte)| **byte != expected)
        {
            return Err(format!(
                "generation {generation}: byte {index} is {byte:#04x}, expected {expected:#04x}"
            ));
        }
        Ok(())
    }

    fn open_retry(client: &Client, path: &str) -> Result<raven_abi::types::Handle, String> {
        let mut attempts = 0u32;
        loop {
            match client.open(path, OPEN_READ_WRITE) {
                Ok(handle) => return Ok(handle),
                Err(error) => {
                    attempts = attempts.saturating_add(1);
                    if attempts >= 600 {
                        return Err(format!("open {path}: {}", error.description()));
                    }
                    let _ = raven_rt::nanosleep(10_000_000);
                }
            }
        }
    }

    fn read_block(
        client: &Client,
        handle: raven_abi::types::Handle,
        buffer: &mut [u8],
    ) -> Result<(), Errno> {
        let request = Request {
            op: Op::Read,
            sector: PARTITION_FIRST,
            count: READ_SECTORS,
            data: &[],
        };
        let mut encoded = vec![0u8; REQUEST_HEADER_LEN];
        let length = request.encode(&mut encoded).map_err(|_| Errno::EINVAL)?;
        let mut response = vec![0u8; REPLY_HEADER_LEN + buffer.len()];
        let read = client.call(handle, &encoded[..length], &mut response)?;
        let (status, payload) = decode_reply(&response[..read]).map_err(|_| Errno::EPROTO)?;
        if status != 0 {
            return Err(Errno((-status) as u16));
        }
        if payload.len() != buffer.len() {
            return Err(Errno::EIO);
        }
        buffer.copy_from_slice(payload);
        Ok(())
    }

    fn flush_block(client: &Client, handle: raven_abi::types::Handle) -> Result<(), String> {
        let request = Request {
            op: Op::Flush,
            sector: 0,
            count: 0,
            data: &[],
        };
        let mut encoded = vec![0u8; REQUEST_HEADER_LEN];
        let length = request
            .encode(&mut encoded)
            .map_err(|_| "encode flush".to_string())?;
        let mut response = vec![0u8; REPLY_HEADER_LEN];
        let read = client
            .call(handle, &encoded[..length], &mut response)
            .map_err(|error| format!("flush call: {}", error.description()))?;
        let (status, _) =
            decode_reply(&response[..read]).map_err(|_| "decode flush".to_string())?;
        if status != 0 {
            return Err(format!("flush status {status}"));
        }
        Ok(())
    }

    fn control(client: &Client, op: SvcOp) -> Result<(), String> {
        let path = format!("svc:/{DISK_SERVICE}");
        let handle = client
            .open(&path, OPEN_READ)
            .map_err(|error| format!("open {path}: {}", error.description()))?;
        let mut response = [0u8; 1];
        let result = client
            .call(handle, &[op.as_u8()], &mut response)
            .map(|_| ())
            .map_err(|error| format!("control {path}: {}", error.description()));
        let _ = client.close(handle);
        result
    }

    fn wait_generation(client: &Client, previous: u64) -> Result<u64, String> {
        for _ in 0..1000 {
            let generation = service_generation(client, DISK_SERVICE)
                .map_err(|error| format!("generation: {}", error.description()))?;
            let running = service_running(client, DISK_SERVICE)
                .map_err(|error| format!("state: {}", error.description()))?;
            if generation != previous && running {
                return Ok(generation);
            }
            let _ = raven_rt::nanosleep(10_000_000);
        }
        Err("driver did not reach the next generation".to_string())
    }

    fn wait_stopped(client: &Client) -> Result<(), String> {
        for _ in 0..1000 {
            if !service_running(client, DISK_SERVICE)
                .map_err(|error| format!("state: {}", error.description()))?
            {
                return Ok(());
            }
            let _ = raven_rt::nanosleep(10_000_000);
        }
        Err("driver did not stop".to_string())
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}

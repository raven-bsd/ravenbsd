// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! GPT scanner tests built from a deterministic in-memory table.

use super::*;
use alloc::vec;

const TOTAL: u64 = 2048;
const PRIMARY_ENTRIES: u64 = 2;
const BACKUP_ENTRIES: u64 = 2015;
const BACKUP_HEADER: u64 = 2047;

#[test]
fn deployed_image_on_larger_media_passes_the_production_scanner() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let directory = root.join(format!("build/pi4-deploy-test-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("scratch directory");
    let source = directory.join("source.img");
    let target = directory.join("card.img");
    let image = valid_image();
    let expected = scan(&image).expect("source GPT");
    std::fs::write(&source, &image).expect("write source");
    for total in [TOTAL, TOTAL + 1, TOTAL * 2] {
        let file = std::fs::File::create(&target).expect("target");
        file.set_len(total * GPT_SECTOR as u64)
            .expect("target size");
        drop(file);
        let output = std::process::Command::new("python3")
            .arg(root.join("scripts/pi4-deploy.py"))
            .arg(&source)
            .arg(&target)
            .output()
            .expect("deployment");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let deployed = std::fs::read(&target).expect("read deployed card");
        let mut source = CountingSource::new(deployed, total);
        assert_eq!(scan_device(&mut source), Ok(expected.clone()));
    }
    std::fs::remove_dir_all(directory).expect("remove scratch");
}

fn put_u32(data: &mut [u8], offset: usize, value: u32) {
    data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(data: &mut [u8], offset: usize, value: u64) {
    data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn write_entry(array: &mut [u8], index: usize, start: u64, end: u64, name: &str) {
    let offset = index * 128;
    array[offset] = 0xaf; // nonzero type GUID
    array[offset + 16] = u8::try_from(index + 1).expect("unique partition GUID");
    put_u64(array, offset + 32, start);
    put_u64(array, offset + 40, end);
    for (slot, unit) in array[offset + 56..offset + 128]
        .chunks_exact_mut(2)
        .zip(name.encode_utf16())
    {
        slot.copy_from_slice(&unit.to_le_bytes());
    }
}

fn refresh_header_crc(disk: &mut [u8], lba: u64) {
    let offset = lba as usize * GPT_SECTOR;
    put_u32(disk, offset + 16, 0);
    let checksum = crc32(&disk[offset..offset + HEADER_SIZE]);
    put_u32(disk, offset + 16, checksum);
}

fn write_header(disk: &mut [u8], lba: u64, entries_lba: u64) {
    let offset = lba as usize * GPT_SECTOR;
    let array_offset = entries_lba as usize * GPT_SECTOR;
    let entries_crc = crc32(&disk[array_offset..array_offset + 128 * 128]);
    let header = &mut disk[offset..offset + GPT_SECTOR];
    header[..8].copy_from_slice(GPT_SIGNATURE);
    put_u32(header, 8, GPT_REVISION);
    put_u32(header, 12, HEADER_SIZE as u32);
    put_u32(header, 24, u32::try_from(lba).expect("lba"));
    put_u32(header, 32, if lba == 1 { BACKUP_HEADER as u32 } else { 1 });
    put_u64(header, 40, 34);
    put_u64(header, 48, 2014);
    header[56..72].copy_from_slice(&[0x11; 16]);
    put_u64(header, 72, entries_lba);
    put_u32(header, 80, 128);
    put_u32(header, 84, 128);
    put_u32(header, 88, entries_crc);
    put_u32(header, 16, 0);
    let checksum = crc32(&header[..HEADER_SIZE]);
    put_u32(header, 16, checksum);
}

fn write_prefix_header(
    disk: &mut [u8],
    lba: u64,
    backup: u64,
    entries_lba: u64,
    first_usable: u64,
    last_usable: u64,
) {
    let offset = lba as usize * GPT_SECTOR;
    let array_offset = entries_lba as usize * GPT_SECTOR;
    let entries_crc = crc32(&disk[array_offset..array_offset + 128 * 128]);
    let header = &mut disk[offset..offset + GPT_SECTOR];
    header[..8].copy_from_slice(GPT_SIGNATURE);
    put_u32(header, 8, GPT_REVISION);
    put_u32(header, 12, HEADER_SIZE as u32);
    put_u32(header, 24, u32::try_from(lba).expect("lba"));
    put_u32(header, 32, u32::try_from(backup).expect("backup"));
    put_u64(header, 40, first_usable);
    put_u64(header, 48, last_usable);
    header[56..72].copy_from_slice(&[0x11; 16]);
    put_u64(header, 72, entries_lba);
    put_u32(header, 80, 128);
    put_u32(header, 84, 128);
    put_u32(header, 88, entries_crc);
    put_u32(header, 16, 0);
    let checksum = crc32(&header[..HEADER_SIZE]);
    put_u32(header, 16, checksum);
}

fn prefix_image(total_sectors: u64, prefix_sectors: u64) -> Vec<u8> {
    let mut disk = vec![0u8; prefix_sectors as usize * GPT_SECTOR];
    disk[510] = 0x55;
    disk[511] = 0xaa;
    disk[450] = 0xee;
    put_u32(&mut disk, 454, 1);
    put_u32(&mut disk, 458, (total_sectors - 1) as u32);
    let mut entries = vec![0u8; 128 * 128];
    write_entry(&mut entries, 0, 34, 100, "first");
    write_entry(&mut entries, 1, 101, 200, "second");
    let array = PRIMARY_ENTRIES as usize * GPT_SECTOR;
    disk[array..array + entries.len()].copy_from_slice(&entries);
    write_prefix_header(
        &mut disk,
        1,
        total_sectors - 1,
        PRIMARY_ENTRIES,
        34,
        total_sectors - 34,
    );
    disk
}

fn valid_image() -> Vec<u8> {
    let mut disk = vec![0u8; TOTAL as usize * GPT_SECTOR];
    disk[510] = 0x55;
    disk[511] = 0xaa;
    disk[450] = 0xee;
    put_u32(&mut disk, 454, 1);
    put_u32(&mut disk, 458, (TOTAL - 1) as u32);
    let mut primary = vec![0u8; 128 * 128];
    write_entry(&mut primary, 0, 34, 100, "first");
    write_entry(&mut primary, 1, 101, 200, "second");
    let mut backup = primary.clone();
    write_entry(&mut backup, 0, 34, 100, "first");
    write_entry(&mut backup, 1, 101, 200, "second");
    disk[PRIMARY_ENTRIES as usize * GPT_SECTOR
        ..PRIMARY_ENTRIES as usize * GPT_SECTOR + primary.len()]
        .copy_from_slice(&primary);
    disk[BACKUP_ENTRIES as usize * GPT_SECTOR..BACKUP_ENTRIES as usize * GPT_SECTOR + backup.len()]
        .copy_from_slice(&backup);
    write_header(&mut disk, 1, PRIMARY_ENTRIES);
    write_header(&mut disk, BACKUP_HEADER, BACKUP_ENTRIES);
    disk
}

#[test]
fn valid_table_scans_two_partitions() {
    let gpt = scan(&valid_image()).expect("gpt");
    assert_eq!(gpt.partitions.len(), 2);
    assert_eq!(gpt.partitions[0].index, 1);
    assert_eq!(gpt.partitions[0].start_lba, 34);
    assert_eq!(gpt.partitions[0].last_lba, 100);
    assert_eq!(gpt.partitions[0].name, "first");
    assert_eq!(gpt.partitions[1].name, "second");
    assert_eq!(gpt.partitions[1].sectors(), 100);
}

#[test]
fn short_image_is_rejected() {
    assert_eq!(scan(&[0u8; 512]), Err(GptError::TooShort));
}

#[test]
fn missing_protective_mbr_is_rejected() {
    let mut disk = valid_image();
    disk[450] = 0;
    assert_eq!(scan(&disk), Err(GptError::NoProtectiveMbr));
}

#[test]
fn corrupted_primary_header_crc_is_rejected() {
    let mut disk = valid_image();
    disk[512 + 24] ^= 0x40;
    assert_eq!(scan(&disk), Err(GptError::BadHeaderCrc));
}

#[test]
fn corrupted_primary_entries_crc_is_rejected() {
    let mut disk = valid_image();
    disk[PRIMARY_ENTRIES as usize * GPT_SECTOR + 1] ^= 0x40;
    assert_eq!(scan(&disk), Err(GptError::BadEntryCrc));
}

#[test]
fn corrupted_backup_header_is_rejected() {
    let mut disk = valid_image();
    disk[BACKUP_HEADER as usize * GPT_SECTOR + 56] ^= 0x40;
    refresh_header_crc(&mut disk, BACKUP_HEADER);
    assert_eq!(scan(&disk), Err(GptError::BackupMismatch));
}

#[test]
fn backup_array_disagreement_is_rejected() {
    let mut disk = valid_image();
    disk[BACKUP_ENTRIES as usize * GPT_SECTOR + 1] ^= 0x40;
    assert_eq!(scan(&disk), Err(GptError::BadEntryCrc));
}

#[test]
fn overlapping_entries_are_rejected() {
    let mut disk = valid_image();
    for base in [PRIMARY_ENTRIES, BACKUP_ENTRIES] {
        let array = base as usize * GPT_SECTOR + 128;
        put_u64(&mut disk, array + 32, 90);
        put_u64(&mut disk, array + 40, 110);
    }
    write_header(&mut disk, 1, PRIMARY_ENTRIES);
    write_header(&mut disk, BACKUP_HEADER, BACKUP_ENTRIES);
    assert_eq!(scan(&disk), Err(GptError::BadEntry));
}

#[test]
fn entry_outside_usable_range_is_rejected() {
    let mut disk = valid_image();
    for base in [PRIMARY_ENTRIES, BACKUP_ENTRIES] {
        let array = base as usize * GPT_SECTOR;
        put_u64(&mut disk, array + 32, 33);
    }
    write_header(&mut disk, 1, PRIMARY_ENTRIES);
    write_header(&mut disk, BACKUP_HEADER, BACKUP_ENTRIES);
    assert_eq!(scan(&disk), Err(GptError::BadEntry));
}

#[test]
fn empty_entry_is_skipped() {
    let mut disk = valid_image();
    disk[BACKUP_ENTRIES as usize * GPT_SECTOR + 128] = 0;
    // Both arrays must be changed before the backup is rechecksummed.
    disk[PRIMARY_ENTRIES as usize * GPT_SECTOR + 128] = 0;
    write_header(&mut disk, 1, PRIMARY_ENTRIES);
    write_header(&mut disk, BACKUP_HEADER, BACKUP_ENTRIES);
    let gpt = scan(&disk).expect("gpt");
    assert_eq!(gpt.partitions.len(), 1);
}

#[test]
fn invalid_utf16_name_is_rejected() {
    let mut disk = valid_image();
    for base in [PRIMARY_ENTRIES, BACKUP_ENTRIES] {
        let array = base as usize * GPT_SECTOR + 56;
        disk[array] = 0x00;
        disk[array + 1] = 0xd8;
    }
    write_header(&mut disk, 1, PRIMARY_ENTRIES);
    write_header(&mut disk, BACKUP_HEADER, BACKUP_ENTRIES);
    assert_eq!(scan(&disk), Err(GptError::BadName));
}

#[test]
fn bad_backup_lba_is_rejected() {
    let mut disk = valid_image();
    put_u32(&mut disk, 512 + 32, 1);
    refresh_header_crc(&mut disk, 1);
    assert_eq!(scan(&disk), Err(GptError::BadHeader));
}

#[test]
fn prefix_scan_accepts_a_standard_last_lba_backup_outside_the_prefix() {
    let prefix = prefix_image(4096, 2048);
    let gpt = scan_prefix(&prefix, 4096).expect("prefix gpt");
    assert_eq!(gpt.partitions.len(), 2);
    assert_eq!(gpt.partitions[0].name, "first");
    assert_eq!(gpt.partitions[1].last_lba, 200);
    assert_eq!(scan(&prefix), Err(GptError::BadHeader));
}

#[test]
fn prefix_scan_validates_an_in_prefix_backup() {
    let image = valid_image();
    let gpt = scan_prefix(&image, TOTAL).expect("in-prefix backup");
    assert_eq!(gpt.partitions.len(), 2);

    let mut broken = image;
    put_u64(&mut broken, BACKUP_HEADER as usize * GPT_SECTOR + 72, 2040);
    refresh_header_crc(&mut broken, BACKUP_HEADER);
    assert_eq!(scan_prefix(&broken, TOTAL), Err(GptError::BadHeader));
}

#[test]
fn prefix_scan_rejects_total_sector_disagreement() {
    let prefix = prefix_image(4096, 2048);
    assert_eq!(scan_prefix(&prefix, 8192), Err(GptError::BadHeader));
}

#[test]
fn prefix_scan_rejects_a_malformed_primary_header() {
    let mut prefix = prefix_image(4096, 2048);
    prefix[512 + 24] ^= 0x40;
    assert_eq!(scan_prefix(&prefix, 4096), Err(GptError::BadHeaderCrc));

    let mut prefix = prefix_image(4096, 2048);
    put_u64(&mut prefix, 512 + 72, 2040);
    refresh_header_crc(&mut prefix, 1);
    assert_eq!(scan_prefix(&prefix, 4096), Err(GptError::BadHeader));
}

#[test]
fn prefix_scan_accepts_a_partition_beyond_the_prefix() {
    let mut prefix = prefix_image(4096, 2048);
    let array = PRIMARY_ENTRIES as usize * GPT_SECTOR;
    put_u64(&mut prefix, array + 32, 3000);
    put_u64(&mut prefix, array + 40, 3100);
    write_prefix_header(&mut prefix, 1, 4095, PRIMARY_ENTRIES, 34, 4062);
    let gpt = scan_prefix(&prefix, 4096).expect("gpt");
    assert_eq!(gpt.partitions[0].start_lba, 3000);
    assert_eq!(gpt.partitions[0].last_lba, 3100);
}

#[test]
fn prefix_scan_rejects_bad_geometry() {
    let mut prefix = prefix_image(4096, 2048);
    put_u64(&mut prefix, 512 + 48, 4096);
    refresh_header_crc(&mut prefix, 1);
    assert_eq!(scan_prefix(&prefix, 4096), Err(GptError::BadHeader));

    let mut prefix = prefix_image(4096, 2048);
    put_u64(&mut prefix, 512 + 40, 33);
    refresh_header_crc(&mut prefix, 1);
    assert_eq!(scan_prefix(&prefix, 4096), Err(GptError::BadHeader));

    let mut prefix = prefix_image(4096, 2048);
    put_u32(&mut prefix, 512 + 32, 2048);
    refresh_header_crc(&mut prefix, 1);
    assert_eq!(scan_prefix(&prefix, 4096), Err(GptError::BadHeader));

    let mut prefix = prefix_image(4096, 2048);
    put_u32(&mut prefix, 512 + 80, 0);
    refresh_header_crc(&mut prefix, 1);
    assert_eq!(scan_prefix(&prefix, 4096), Err(GptError::BadHeader));

    let mut prefix = prefix_image(4096, 2048);
    put_u32(&mut prefix, 512 + 84, 64);
    refresh_header_crc(&mut prefix, 1);
    assert_eq!(scan_prefix(&prefix, 4096), Err(GptError::BadHeader));

    assert_eq!(scan_prefix(&[], 0), Err(GptError::TooShort));
}

#[test]
fn prefix_scan_rejects_bad_entries_and_missing_mbr() {
    let mut prefix = prefix_image(4096, 2048);
    let array = PRIMARY_ENTRIES as usize * GPT_SECTOR;
    put_u64(&mut prefix, array + 128 + 32, 90);
    write_prefix_header(&mut prefix, 1, 4095, PRIMARY_ENTRIES, 34, 4062);
    assert_eq!(scan_prefix(&prefix, 4096), Err(GptError::BadEntry));

    let mut prefix = prefix_image(4096, 2048);
    prefix[450] = 0;
    assert_eq!(scan_prefix(&prefix, 4096), Err(GptError::NoProtectiveMbr));

    let mut prefix = prefix_image(4096, 2048);
    prefix[array + 1] ^= 0x40;
    assert_eq!(scan_prefix(&prefix, 4096), Err(GptError::BadEntryCrc));
}

fn write_table_header(
    disk: &mut [u8],
    lba: u64,
    backup: u64,
    entries_lba: u64,
    entry_count: u32,
    first_usable: u64,
    last_usable: u64,
) {
    let offset = lba as usize * GPT_SECTOR;
    let array_offset = entries_lba as usize * GPT_SECTOR;
    let entry_bytes = entry_count as usize * ENTRY_MIN_SIZE;
    let entries_crc = crc32(&disk[array_offset..array_offset + entry_bytes]);
    let header = &mut disk[offset..offset + GPT_SECTOR];
    header[..8].copy_from_slice(GPT_SIGNATURE);
    put_u32(header, 8, GPT_REVISION);
    put_u32(header, 12, HEADER_SIZE as u32);
    put_u64(header, 24, lba);
    put_u64(header, 32, backup);
    put_u64(header, 40, first_usable);
    put_u64(header, 48, last_usable);
    header[56..72].copy_from_slice(&[0x11; 16]);
    put_u64(header, 72, entries_lba);
    put_u32(header, 80, entry_count);
    put_u32(header, 84, ENTRY_MIN_SIZE as u32);
    put_u32(header, 88, entries_crc);
    put_u32(header, 16, 0);
    let checksum = crc32(&header[..HEADER_SIZE]);
    put_u32(header, 16, checksum);
}

fn device_image(total_sectors: u64, entry_count: u32, primary_entries: u64) -> Vec<u8> {
    let entry_bytes = entry_count as usize * ENTRY_MIN_SIZE;
    let array_sectors = (entry_bytes.div_ceil(GPT_SECTOR)) as u64;
    let backup_entries = total_sectors - 1 - array_sectors;
    let first_usable = primary_entries + array_sectors;
    let last_usable = backup_entries - 1;
    let mut disk = vec![0u8; total_sectors as usize * GPT_SECTOR];
    disk[510] = 0x55;
    disk[511] = 0xaa;
    disk[450] = 0xee;
    put_u32(&mut disk, 454, 1);
    put_u32(
        &mut disk,
        458,
        u32::try_from(total_sectors - 1).expect("total"),
    );
    let mut entries = vec![0u8; entry_bytes];
    write_entry(&mut entries, 0, first_usable, first_usable + 10, "first");
    write_entry(
        &mut entries,
        1,
        first_usable + 11,
        first_usable + 20,
        "second",
    );
    for base in [primary_entries, backup_entries] {
        let offset = base as usize * GPT_SECTOR;
        disk[offset..offset + entry_bytes].copy_from_slice(&entries);
    }
    write_table_header(
        &mut disk,
        1,
        total_sectors - 1,
        primary_entries,
        entry_count,
        first_usable,
        last_usable,
    );
    write_table_header(
        &mut disk,
        total_sectors - 1,
        1,
        backup_entries,
        entry_count,
        first_usable,
        last_usable,
    );
    disk
}

struct CountingSource {
    image: Vec<u8>,
    total: u64,
    requested: u64,
    reads: Vec<(u64, u64)>,
    fail_at: Option<u64>,
}

impl CountingSource {
    fn new(image: Vec<u8>, total: u64) -> Self {
        Self {
            image,
            total,
            requested: 0,
            reads: Vec::new(),
            fail_at: None,
        }
    }

    fn requested(&self) -> u64 {
        self.requested
    }
}

impl SectorSource for CountingSource {
    fn total_sectors(&self) -> u64 {
        self.total
    }

    fn read_sectors(&mut self, lba: u64, buffer: &mut [u8]) -> Result<(), GptError> {
        if buffer.is_empty() || !buffer.len().is_multiple_of(GPT_SECTOR) {
            return Err(GptError::BadHeader);
        }
        if self.fail_at == Some(lba) {
            return Err(GptError::Io);
        }
        let start = usize::try_from(lba)
            .map_err(|_| GptError::Io)?
            .checked_mul(GPT_SECTOR)
            .ok_or(GptError::Io)?;
        let end = start.checked_add(buffer.len()).ok_or(GptError::Io)?;
        let bytes = self.image.get(start..end).ok_or(GptError::Io)?;
        buffer.copy_from_slice(bytes);
        let count = (buffer.len() / GPT_SECTOR) as u64;
        self.requested = self.requested.checked_add(count).ok_or(GptError::Io)?;
        self.reads.push((lba, count));
        Ok(())
    }
}

#[test]
fn device_scan_reads_67_sectors_for_a_128_entry_table() {
    let image = valid_image();
    let mut source = CountingSource::new(image.clone(), TOTAL);
    let gpt = scan_device(&mut source).expect("device gpt");
    assert_eq!(source.requested(), 67);
    assert_eq!(
        source.reads,
        vec![
            (0, 1),
            (1, 1),
            (PRIMARY_ENTRIES, 32),
            (BACKUP_HEADER, 1),
            (BACKUP_ENTRIES, 32),
        ]
    );
    assert!(!source.reads.iter().any(|(_, count)| *count == 2048));
    assert_eq!(gpt.partitions, scan(&image).expect("image gpt").partitions);
}

#[test]
fn device_scan_bounds_a_256_entry_table() {
    let image = device_image(4096, 256, 2);
    let mut source = CountingSource::new(image.clone(), 4096);
    let gpt = scan_device(&mut source).expect("device gpt");
    assert_eq!(source.requested(), 131);
    assert_eq!(gpt.partitions, scan(&image).expect("image gpt").partitions);
}

#[test]
fn device_scan_reads_the_declared_entry_lba() {
    let image = device_image(TOTAL, 128, 40);
    let mut source = CountingSource::new(image.clone(), TOTAL);
    let gpt = scan_device(&mut source).expect("device gpt");
    assert_eq!(source.requested(), 67);
    assert!(source.reads.contains(&(40, 32)));
    assert_eq!(gpt.partitions, scan(&image).expect("image gpt").partitions);
}

#[test]
fn device_scan_always_validates_the_backup() {
    let image = valid_image();
    let array = BACKUP_ENTRIES as usize * GPT_SECTOR;
    let mut corrupt = image.clone();
    corrupt[array + 1] ^= 0x40;
    assert_eq!(
        scan_device(&mut CountingSource::new(corrupt, TOTAL)),
        Err(GptError::BadEntryCrc)
    );

    let mut corrupt = image.clone();
    corrupt[BACKUP_HEADER as usize * GPT_SECTOR + 56] ^= 0x40;
    refresh_header_crc(&mut corrupt, BACKUP_HEADER);
    assert_eq!(
        scan_device(&mut CountingSource::new(corrupt, TOTAL)),
        Err(GptError::BackupMismatch)
    );

    let mut corrupt = image;
    corrupt[BACKUP_HEADER as usize * GPT_SECTOR + 24 + 7] ^= 0x40;
    refresh_header_crc(&mut corrupt, BACKUP_HEADER);
    assert_eq!(
        scan_device(&mut CountingSource::new(corrupt, TOTAL)),
        Err(GptError::BadHeader)
    );
}

#[test]
fn device_scan_rejects_a_backup_outside_the_last_lba() {
    let mut image = valid_image();
    put_u64(&mut image, 512 + 32, BACKUP_HEADER - 1);
    refresh_header_crc(&mut image, 1);
    assert_eq!(
        scan_device(&mut CountingSource::new(image, TOTAL)),
        Err(GptError::BadHeader)
    );
}

#[test]
fn device_scan_rejects_a_backup_array_outside_its_last_lba_slot() {
    let mut image = valid_image();
    put_u64(
        &mut image,
        BACKUP_HEADER as usize * GPT_SECTOR + 72,
        PRIMARY_ENTRIES,
    );
    refresh_header_crc(&mut image, BACKUP_HEADER);
    assert_eq!(
        scan_device(&mut CountingSource::new(image, TOTAL)),
        Err(GptError::BadHeader)
    );
}

#[test]
fn device_scan_rejects_impossible_geometry() {
    let mut image = valid_image();
    put_u64(&mut image, 512 + 72, TOTAL);
    refresh_header_crc(&mut image, 1);
    assert_eq!(
        scan_device(&mut CountingSource::new(image, TOTAL)),
        Err(GptError::BadHeader)
    );

    let mut image = valid_image();
    put_u64(&mut image, 512 + 40, 33);
    refresh_header_crc(&mut image, 1);
    assert_eq!(
        scan_device(&mut CountingSource::new(image, TOTAL)),
        Err(GptError::BadHeader)
    );

    let mut image = valid_image();
    put_u64(&mut image, 512 + 48, TOTAL);
    refresh_header_crc(&mut image, 1);
    assert_eq!(
        scan_device(&mut CountingSource::new(image, TOTAL)),
        Err(GptError::BadHeader)
    );

    let mut image = valid_image();
    put_u32(&mut image, 512 + 80, 0);
    refresh_header_crc(&mut image, 1);
    assert_eq!(
        scan_device(&mut CountingSource::new(image, TOTAL)),
        Err(GptError::BadHeader)
    );

    let mut image = valid_image();
    put_u32(&mut image, 512 + 80, 257);
    refresh_header_crc(&mut image, 1);
    assert_eq!(
        scan_device(&mut CountingSource::new(image, TOTAL)),
        Err(GptError::BadHeader)
    );
}

#[test]
fn device_scan_fails_closed_on_short_reads_and_io_errors() {
    let image = valid_image();
    let truncated = image[..100 * GPT_SECTOR].to_vec();
    assert_eq!(
        scan_device(&mut CountingSource::new(truncated, TOTAL)),
        Err(GptError::Io)
    );

    let mut source = CountingSource::new(image, TOTAL);
    source.fail_at = Some(2);
    assert_eq!(scan_device(&mut source), Err(GptError::Io));
}

#[test]
fn device_scan_stops_after_a_bad_protective_mbr() {
    let mut image = valid_image();
    image[450] = 0;
    let mut source = CountingSource::new(image, TOTAL);
    assert_eq!(scan_device(&mut source), Err(GptError::NoProtectiveMbr));
    assert_eq!(source.requested(), 1);
}

#[test]
fn raw_copy_scans_only_the_declared_gpt_on_each_boot() {
    let image = valid_image();
    let expected = scan(&image).unwrap();
    let gib = (1_u64 << 30) / GPT_SECTOR as u64;
    for total in [TOTAL, TOTAL + 1, TOTAL * 2, 16 * gib, 64 * gib] {
        // A read past the copied image fails even on the large virtual cards.
        let mut card = CountingSource::new(image.clone(), total);
        for boot in 1..=2 {
            let gpt = scan_device(&mut card).unwrap_or_else(|e| panic!("{total} sectors: {e:?}"));
            assert_eq!(gpt.disk_guid, expected.disk_guid);
            assert_eq!(gpt.partitions, expected.partitions);
            assert_eq!(
                gpt.noncanonical_backup_lba,
                (total > TOTAL).then_some(BACKUP_HEADER)
            );
            assert_eq!(card.requested(), boot * 67);
            assert_eq!(card.image, image);
        }
    }
}

#[test]
fn raw_copy_ignores_a_stale_gpt_but_never_recovers_from_it() {
    let mut old = device_image(TOTAL * 2, 128, 2);
    for lba in [1, TOTAL * 2 - 1] {
        old[lba as usize * GPT_SECTOR + 56] ^= 1;
        refresh_header_crc(&mut old, lba);
    }
    let stale = scan(&old).unwrap();
    let image = valid_image();
    old[..image.len()].copy_from_slice(&image);
    let mut card = CountingSource::new(old.clone(), TOTAL * 2);
    let gpt = scan_device(&mut card).unwrap();
    assert_ne!(gpt.disk_guid, stale.disk_guid);
    assert_ne!(gpt.partitions, stale.partitions);
    assert_eq!(gpt, scan(&old).unwrap());
    assert_eq!(gpt, scan_prefix(&image, TOTAL * 2).unwrap());
    assert!(card.reads.iter().all(|(lba, n)| lba + n <= TOTAL));
    for lba in [1, BACKUP_HEADER] {
        card.image = old.clone();
        card.image[lba as usize * GPT_SECTOR..][..GPT_SECTOR].fill(0);
        assert_eq!(scan_device(&mut card), Err(GptError::BadHeader));
    }
}

fn reject_raw_copy(image: &[u8], error: GptError) {
    let mut disk = image.to_vec();
    disk.resize(TOTAL as usize * GPT_SECTOR * 2, 0);
    assert_eq!(
        scan_device(&mut CountingSource::new(disk.clone(), TOTAL * 2)),
        Err(error)
    );
    assert_eq!(scan(&disk), Err(error));
    assert_eq!(scan_prefix(image, TOTAL * 2), Err(error));
}

#[test]
fn raw_copy_requires_both_header_and_array_crcs() {
    for (lba, error) in [
        (1, GptError::BadHeaderCrc),
        (BACKUP_HEADER, GptError::BadHeaderCrc),
        (PRIMARY_ENTRIES, GptError::BadEntryCrc),
        (BACKUP_ENTRIES, GptError::BadEntryCrc),
    ] {
        let mut image = valid_image();
        image[lba as usize * GPT_SECTOR + 56] ^= 1;
        reject_raw_copy(&image, error);
    }
}

#[test]
fn raw_copy_requires_agreeing_headers_and_independent_arrays() {
    let backup = BACKUP_HEADER as usize * GPT_SECTOR;
    for field in [32, 40, 48, 56] {
        let mut image = valid_image();
        image[backup + field] ^= 2;
        refresh_header_crc(&mut image, BACKUP_HEADER);
        reject_raw_copy(&image, GptError::BackupMismatch);
    }
    let mut image = valid_image();
    put_u64(&mut image, backup + 72, PRIMARY_ENTRIES);
    refresh_header_crc(&mut image, BACKUP_HEADER);
    reject_raw_copy(&image, GptError::BadHeader);

    let mut image = valid_image();
    image[BACKUP_ENTRIES as usize * GPT_SECTOR + 16] ^= 8;
    write_header(&mut image, BACKUP_HEADER, BACKUP_ENTRIES);
    reject_raw_copy(&image, GptError::BackupMismatch);
}

#[test]
fn raw_copy_rejects_bad_ranges_and_partition_identities() {
    for (offset, value) in [(32, 100), (40, BACKUP_ENTRIES), (32, 201), (16, 0), (16, 1)] {
        let mut image = valid_image();
        for lba in [PRIMARY_ENTRIES, BACKUP_ENTRIES] {
            put_u64(&mut image, lba as usize * GPT_SECTOR + 128 + offset, value);
        }
        write_header(&mut image, 1, PRIMARY_ENTRIES);
        write_header(&mut image, BACKUP_HEADER, BACKUP_ENTRIES);
        reject_raw_copy(&image, GptError::BadEntry);
    }
}

#[test]
fn raw_copy_rejects_inconsistent_protective_extent_or_disk_guid() {
    for offset in [450, 454, 458, 466] {
        let mut image = valid_image();
        image[offset] ^= 1;
        reject_raw_copy(&image, GptError::NoProtectiveMbr);
    }
    let mut image = valid_image();
    for lba in [1, BACKUP_HEADER] {
        image[lba as usize * GPT_SECTOR + 56..][..16].fill(0);
        refresh_header_crc(&mut image, lba);
    }
    reject_raw_copy(&image, GptError::BadHeader);
}

#[test]
fn raw_copy_requires_a_complete_image_even_for_a_prefix() {
    let mut image = valid_image();
    image.pop();
    assert_eq!(scan(&image), Err(GptError::BadHeader));
    assert_eq!(scan_prefix(&image, TOTAL * 2), Err(GptError::BadHeader));
    let mut card = CountingSource::new(image, TOTAL * 2);
    assert_eq!(scan_device(&mut card), Err(GptError::Io));
    card.total = TOTAL - 1;
    assert_eq!(scan_device(&mut card), Err(GptError::BadHeader));
}

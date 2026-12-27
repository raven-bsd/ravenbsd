// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounds-checked GPT scanner.
//!
//! It validates the protective MBR, the primary and backup headers, both entry
//! arrays, the header and array CRCs, usable ranges and non-overlap.  A corrupt
//! table is an error; the caller must not guess partitions.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// GPT sector size.
pub const GPT_SECTOR: usize = 512;
const HEADER_SIZE: usize = 92;
const ENTRY_MIN_SIZE: usize = 128;
const MAX_ENTRIES: usize = 256;
const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";
const GPT_REVISION: u32 = 0x0001_0000;

/// Why a GPT image was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GptError {
    /// Image is shorter than the protective MBR, header and entry array.
    TooShort,
    /// The protective MBR signature or partition type is missing.
    NoProtectiveMbr,
    /// A header signature, revision, size or geometry is invalid.
    BadHeader,
    /// A header CRC does not match.
    BadHeaderCrc,
    /// An entry-array CRC does not match.
    BadEntryCrc,
    /// An entry has an invalid range or overlaps another.
    BadEntry,
    /// A UTF-16 partition name is invalid.
    BadName,
    /// The primary and backup headers disagree.
    BackupMismatch,
    /// A device read failed or returned a short result.
    Io,
}

/// One partition from a validated GPT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Partition {
    /// One-based index.
    pub index: u32,
    /// First sector.
    pub start_lba: u64,
    /// Last sector, inclusive.
    pub last_lba: u64,
    /// UTF-8 partition name; empty when the entry has no name.
    pub name: String,
}

impl Partition {
    /// Sector count.
    pub const fn sectors(&self) -> u64 {
        self.last_lba
            .saturating_sub(self.start_lba)
            .saturating_add(1)
    }
}

/// A validated GPT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gpt {
    /// Disk GUID bytes.
    pub disk_guid: [u8; 16],
    /// Validated backup inside a larger device, or `None` for normal end placement.
    pub noncanonical_backup_lba: Option<u64>,
    /// Partitions in entry order.
    pub partitions: Vec<Partition>,
}

/// A whole-device source for bounded GPT discovery.
///
/// `read_sectors` must fill `buffer` completely with whole sectors starting at
/// `lba`, or return an error. A short read is an I/O failure.
pub trait SectorSource {
    /// Total device length in 512-byte sectors.
    fn total_sectors(&self) -> u64;
    /// Read whole sectors starting at `lba` into `buffer`.
    fn read_sectors(&mut self, lba: u64, buffer: &mut [u8]) -> Result<(), GptError>;
}

struct Header {
    current_lba: u64,
    backup_lba: u64,
    first_usable: u64,
    last_usable: u64,
    disk_guid: [u8; 16],
    entries_lba: u64,
    entry_count: u32,
    entry_size: u32,
    entries_crc: u32,
}

/// Discover a GPT by reading only the sectors it validates.
///
/// The read set is the protective MBR, the primary header, the primary entry
/// array at its declared LBA, the backup header at AlternateLBA and the backup
/// entry array at its declared LBA. A 128-entry table with both copies reads
/// 67 sectors regardless of device size; a 256-entry table reads 131.
pub fn scan_device<S: SectorSource + ?Sized>(source: &mut S) -> Result<Gpt, GptError> {
    discover(source, None)
}

fn discover<S: SectorSource + ?Sized>(
    source: &mut S,
    prefix: Option<u64>,
) -> Result<Gpt, GptError> {
    let total_sectors = source.total_sectors();
    let available = prefix.unwrap_or(total_sectors);
    if available < 34 || available > total_sectors {
        return Err(GptError::TooShort);
    }

    let mut sector = [0u8; GPT_SECTOR];
    source.read_sectors(0, &mut sector)?;
    let protected = validate_protective_mbr(&sector)?;

    source.read_sectors(1, &mut sector)?;
    let primary = parse_header_sector(&sector, 1, total_sectors)?;
    let backup_array = validate_geometry(&primary, total_sectors)?;
    if protected != u32::try_from(primary.backup_lba).unwrap_or(u32::MAX) {
        return Err(GptError::NoProtectiveMbr);
    }
    let primary_entries = read_array(source, &primary, available)?;

    // A raw copy may leave a previous disk's GPT at the physical end. Only
    // the validated primary names our backup. Never search for a substitute.
    let interior = primary.backup_lba != total_sectors - 1;
    if primary.backup_lba < available {
        source.read_sectors(primary.backup_lba, &mut sector)?;
        let backup = parse_header_sector(&sector, primary.backup_lba, total_sectors)?;
        if !headers_agree(&primary, &backup) {
            return Err(GptError::BackupMismatch);
        }
        if backup.entries_lba != backup_array {
            return Err(GptError::BadHeader);
        }
        let backup_entries = read_array(source, &backup, available)?;
        if primary_entries != backup_entries {
            return Err(GptError::BackupMismatch);
        }
    } else if interior {
        // A prefix alone cannot establish that an interior GPT is complete.
        return Err(GptError::BadHeader);
    }

    let partitions = collect_partitions(&primary, &primary_entries)?;
    Ok(Gpt {
        disk_guid: primary.disk_guid,
        noncanonical_backup_lba: interior.then_some(primary.backup_lba),
        partitions,
    })
}

struct SliceSource<'a> {
    bytes: &'a [u8],
    total: u64,
}

impl SectorSource for SliceSource<'_> {
    fn total_sectors(&self) -> u64 {
        self.total
    }

    fn read_sectors(&mut self, lba: u64, buffer: &mut [u8]) -> Result<(), GptError> {
        let start = usize::try_from(lba)
            .ok()
            .and_then(|n| n.checked_mul(GPT_SECTOR))
            .ok_or(GptError::BadHeader)?;
        let end = start.checked_add(buffer.len()).ok_or(GptError::BadHeader)?;
        buffer.copy_from_slice(self.bytes.get(start..end).ok_or(GptError::BadHeader)?);
        Ok(())
    }
}

/// Scan a complete GPT image using the same checks as a block device.
pub fn scan(disk: &[u8]) -> Result<Gpt, GptError> {
    scan_prefix(disk, (disk.len() / GPT_SECTOR) as u64)
}

/// Scan a bounded GPT prefix from a device whose full size is `total_sectors`.
///
/// Only a physical-end backup outside the prefix may be omitted. An interior
/// backup must be present and agree with the primary, just as on a live disk.
pub fn scan_prefix(prefix: &[u8], total_sectors: u64) -> Result<Gpt, GptError> {
    if !prefix.len().is_multiple_of(GPT_SECTOR) {
        return Err(GptError::BadHeader);
    }
    let mut source = SliceSource {
        bytes: prefix,
        total: total_sectors,
    };
    discover(&mut source, Some((prefix.len() / GPT_SECTOR) as u64))
}

fn validate_protective_mbr(mbr: &[u8; GPT_SECTOR]) -> Result<u32, GptError> {
    if mbr[510..] != [0x55, 0xaa] || mbr[450] != 0xee || mbr[462..510] != [0; 48] {
        return Err(GptError::NoProtectiveMbr);
    }
    if u32::from_le_bytes(mbr[454..458].try_into().map_err(|_| GptError::TooShort)?) != 1 {
        return Err(GptError::NoProtectiveMbr);
    }
    Ok(u32::from_le_bytes(
        mbr[458..462].try_into().map_err(|_| GptError::TooShort)?,
    ))
}

/// Return the only valid start LBA for the backup array.
fn validate_geometry(header: &Header, total_sectors: u64) -> Result<u64, GptError> {
    if header.first_usable < 2
        || header.first_usable > header.last_usable
        || header.last_usable >= total_sectors
        || header.backup_lba <= header.last_usable
    {
        return Err(GptError::BadHeader);
    }
    let array_len = u64::from(header.entry_count)
        .checked_mul(u64::from(header.entry_size))
        .ok_or(GptError::BadHeader)?;
    let array_sectors = array_len.div_ceil(GPT_SECTOR as u64);
    let primary_end = header
        .entries_lba
        .checked_add(array_sectors)
        .ok_or(GptError::BadHeader)?;
    if primary_end > total_sectors || header.first_usable < primary_end {
        return Err(GptError::BadHeader);
    }
    let backup_start = header
        .backup_lba
        .checked_sub(array_sectors)
        .ok_or(GptError::BadHeader)?;
    if header.last_usable >= backup_start {
        return Err(GptError::BadHeader);
    }
    Ok(backup_start)
}

fn collect_partitions(header: &Header, entries: &[u8]) -> Result<Vec<Partition>, GptError> {
    let mut partitions: Vec<Partition> = Vec::new();
    for index in 0..header.entry_count as usize {
        let offset = index
            .checked_mul(header.entry_size as usize)
            .ok_or(GptError::BadEntry)?;
        let entry = entries
            .get(offset..offset + ENTRY_MIN_SIZE)
            .ok_or(GptError::BadEntry)?;
        let type_guid = entry.get(..16).ok_or(GptError::BadEntry)?;
        if type_guid.iter().all(|byte| *byte == 0) {
            continue;
        }
        let guid = &entry[16..32];
        if guid == [0; 16] {
            return Err(GptError::BadEntry);
        }
        let first = u64::from_le_bytes(entry[32..40].try_into().map_err(|_| GptError::BadEntry)?);
        let last = u64::from_le_bytes(entry[40..48].try_into().map_err(|_| GptError::BadEntry)?);
        if first < header.first_usable || last > header.last_usable || first > last {
            return Err(GptError::BadEntry);
        }
        for previous in &partitions {
            let base = (previous.index as usize - 1) * ENTRY_MIN_SIZE;
            if entries[base + 16..base + 32] == *guid
                || (first <= previous.last_lba && previous.start_lba <= last)
            {
                return Err(GptError::BadEntry);
            }
        }
        let name = decode_name(&entry[56..128])?;
        partitions.push(Partition {
            index: u32::try_from(index + 1).map_err(|_| GptError::BadEntry)?,
            start_lba: first,
            last_lba: last,
            name,
        });
    }
    Ok(partitions)
}

fn parse_header_sector(sector: &[u8], lba: u64, total_sectors: u64) -> Result<Header, GptError> {
    if sector.get(..8) != Some(GPT_SIGNATURE) {
        return Err(GptError::BadHeader);
    }
    let revision = u32::from_le_bytes(sector[8..12].try_into().map_err(|_| GptError::BadHeader)?);
    if revision != GPT_REVISION {
        return Err(GptError::BadHeader);
    }
    let size = u32::from_le_bytes(sector[12..16].try_into().map_err(|_| GptError::BadHeader)?);
    if !(HEADER_SIZE as u32..=GPT_SECTOR as u32).contains(&size) {
        return Err(GptError::BadHeader);
    }
    let size = size as usize;
    let expected = u32::from_le_bytes(sector[16..20].try_into().map_err(|_| GptError::BadHeader)?);
    let mut header = sector[..size].to_vec();
    header[16..20].fill(0);
    if crc32(&header) != expected {
        return Err(GptError::BadHeaderCrc);
    }
    let current_lba =
        u64::from_le_bytes(sector[24..32].try_into().map_err(|_| GptError::BadHeader)?);
    let backup_lba =
        u64::from_le_bytes(sector[32..40].try_into().map_err(|_| GptError::BadHeader)?);
    let first_usable =
        u64::from_le_bytes(sector[40..48].try_into().map_err(|_| GptError::BadHeader)?);
    let last_usable =
        u64::from_le_bytes(sector[48..56].try_into().map_err(|_| GptError::BadHeader)?);
    let mut disk_guid = [0u8; 16];
    disk_guid.copy_from_slice(&sector[56..72]);
    let entries_lba =
        u64::from_le_bytes(sector[72..80].try_into().map_err(|_| GptError::BadHeader)?);
    let entry_count =
        u32::from_le_bytes(sector[80..84].try_into().map_err(|_| GptError::BadHeader)?);
    let entry_size =
        u32::from_le_bytes(sector[84..88].try_into().map_err(|_| GptError::BadHeader)?);
    let entries_crc =
        u32::from_le_bytes(sector[88..92].try_into().map_err(|_| GptError::BadHeader)?);
    if current_lba != lba
        || sector[20..24] != [0; 4]
        || disk_guid == [0; 16]
        || backup_lba >= total_sectors
        || entries_lba < 2
        || entries_lba >= total_sectors
        || entry_count == 0
        || entry_count as usize > MAX_ENTRIES
        || entry_size as usize != ENTRY_MIN_SIZE
    {
        return Err(GptError::BadHeader);
    }
    Ok(Header {
        current_lba,
        backup_lba,
        first_usable,
        last_usable,
        disk_guid,
        entries_lba,
        entry_count,
        entry_size,
        entries_crc,
    })
}

fn headers_agree(primary: &Header, backup: &Header) -> bool {
    backup.current_lba == primary.backup_lba
        && backup.backup_lba == 1
        && backup.disk_guid == primary.disk_guid
        && backup.first_usable == primary.first_usable
        && backup.last_usable == primary.last_usable
        && backup.entry_count == primary.entry_count
        && backup.entry_size == primary.entry_size
        && backup.entries_crc == primary.entries_crc
}

fn read_array<S: SectorSource + ?Sized>(
    source: &mut S,
    header: &Header,
    total_sectors: u64,
) -> Result<Vec<u8>, GptError> {
    let length = (header.entry_count as usize)
        .checked_mul(header.entry_size as usize)
        .ok_or(GptError::BadHeader)?;
    let sectors = length.div_ceil(GPT_SECTOR);
    let end = header
        .entries_lba
        .checked_add(sectors as u64)
        .ok_or(GptError::BadHeader)?;
    if end > total_sectors {
        return Err(GptError::BadHeader);
    }
    let mut array = vec![0u8; sectors * GPT_SECTOR];
    source.read_sectors(header.entries_lba, &mut array)?;
    array.truncate(length);
    if crc32(&array) != header.entries_crc {
        return Err(GptError::BadEntryCrc);
    }
    Ok(array)
}

fn decode_name(bytes: &[u8]) -> Result<String, GptError> {
    let mut units = Vec::new();
    for pair in bytes.chunks_exact(2).take(36) {
        let unit = u16::from_le_bytes([pair[0], pair[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    String::from_utf16(&units).map_err(|_| GptError::BadName)
}

/// Standard reflected CRC-32 (the polynomial used by GPT).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
#[path = "gpt_ut.rs"]
mod tests;

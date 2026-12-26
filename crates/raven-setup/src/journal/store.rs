// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Checksummed, sequence-numbered durable journal file store.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::wire::{ErrorCode, ProtocolError};

use super::record::JournalRecord;

#[derive(Debug, Serialize, Deserialize)]
struct JournalEnvelope {
    sequence: u64,
    checksum: String,
    record: JournalRecord,
}

/// Durable file-backed journal store. Records are private `0600` files under a private directory.
#[derive(Debug)]
pub struct JournalStore {
    root: PathBuf,
    sequence: u64,
    records: BTreeMap<String, JournalRecord>,
}

impl JournalStore {
    /// Open or create the journal root and verify all existing records.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, ProtocolError> {
        let root = root.into();
        if !root.exists() {
            fs::create_dir_all(&root).map_err(journal_error)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
                    .map_err(journal_error)?;
            }
        }
        if !root.is_dir() {
            return Err(ProtocolError::new(
                ErrorCode::Journal,
                format!("journal root `{}` is not a directory", root.display()),
            ));
        }
        let mut sequence = 0;
        let mut records = BTreeMap::new();
        for entry in fs::read_dir(&root).map_err(journal_error)? {
            let entry = entry.map_err(journal_error)?;
            let path = entry.path();
            if !path.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let envelope = read_envelope(&path)?;
            if envelope.sequence > sequence {
                sequence = envelope.sequence;
            }
            let id = envelope.record.id().to_owned();
            if records.insert(id.clone(), envelope.record).is_some() {
                return Err(ProtocolError::new(
                    ErrorCode::Journal,
                    format!("duplicate journal record id `{id}`"),
                ));
            }
        }
        Ok(Self {
            root,
            sequence,
            records,
        })
    }

    /// Journal directory path.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Current sequence number.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Write-ahead put: write and rename a checksummed envelope, then commit the journal
    /// directory before the caller mutates external state.
    ///
    /// RavenBSD UFS/WAPBL commits the staged file data, inode and directory entry together in
    /// one filesystem transaction; one directory fsync is the durable barrier for the rename.
    pub fn put(&mut self, record: JournalRecord) -> Result<(), ProtocolError> {
        let id = record.id().to_owned();
        if id.trim().is_empty() {
            return Err(ProtocolError::new(
                ErrorCode::Journal,
                "journal record id must not be empty",
            ));
        }
        let next = self.sequence.saturating_add(1);
        let checksum = checksum_pair(next, &record)?;
        let envelope = JournalEnvelope {
            sequence: next,
            checksum,
            record,
        };
        let bytes = serde_json::to_vec(&envelope).map_err(json_error)?;
        let target = self.path_for(&id);
        let temp = self
            .root
            .join(format!(".tmp-{}-{next}.json", std::process::id()));
        let write_result = (|| -> Result<(), ProtocolError> {
            let mut options = OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temp).map_err(journal_error)?;
            file.write_all(&bytes).map_err(journal_error)?;
            drop(file);
            fs::rename(&temp, &target).map_err(journal_error)?;
            sync_dir(&self.root)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temp);
            return write_result;
        }
        self.sequence = next;
        self.records.insert(id, envelope.record);
        Ok(())
    }

    /// Fetch a record by id.
    pub fn get(&self, id: &str) -> Option<&JournalRecord> {
        self.records.get(id)
    }

    /// All records.
    pub fn records(&self) -> impl Iterator<Item = &JournalRecord> {
        self.records.values()
    }

    /// Remove one record file.
    pub fn remove(&mut self, id: &str) -> Result<(), ProtocolError> {
        if self.records.remove(id).is_some() {
            let path = self.path_for(id);
            if path.exists() {
                fs::remove_file(path).map_err(journal_error)?;
                sync_dir(&self.root)?;
            }
        }
        Ok(())
    }

    /// Remove terminal records older than `cutoff`; recovery-required/terminal-failed records are
    /// never removed.
    pub fn cleanup_terminal(&mut self, cutoff: u64) -> Result<usize, ProtocolError> {
        let expired: Vec<String> = self
            .records
            .iter()
            .filter(|(_, record)| record.removable_at(cutoff))
            .map(|(id, _)| id.clone())
            .collect();
        let count = expired.len();
        for id in expired {
            self.remove(&id)?;
        }
        Ok(count)
    }

    fn path_for(&self, id: &str) -> PathBuf {
        let safe: String = id
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        self.root.join(format!("{safe}.json"))
    }
}

fn read_envelope(path: &Path) -> Result<JournalEnvelope, ProtocolError> {
    let mut text = String::new();
    File::open(path)
        .and_then(|mut file| file.read_to_string(&mut text))
        .map_err(journal_error)?;
    let envelope: JournalEnvelope = serde_json::from_str(&text).map_err(json_error)?;
    let expected = checksum_pair(envelope.sequence, &envelope.record)?;
    if envelope.checksum != expected {
        return Err(ProtocolError::new(
            ErrorCode::Journal,
            format!("journal checksum mismatch in `{}`", path.display()),
        ));
    }
    Ok(envelope)
}

fn checksum_pair(sequence: u64, record: &JournalRecord) -> Result<String, ProtocolError> {
    let payload = serde_json::to_vec(&(sequence, record)).map_err(json_error)?;
    Ok(format!("{:016x}", fnv1a(&payload)))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

fn sync_dir(path: &Path) -> Result<(), ProtocolError> {
    let dir = File::open(path).map_err(journal_error)?;
    dir.sync_all().map_err(journal_error)
}

fn journal_error(error: std::io::Error) -> ProtocolError {
    ProtocolError::new(ErrorCode::Journal, format!("journal error: {error}"))
}

fn json_error(error: serde_json::Error) -> ProtocolError {
    ProtocolError::new(ErrorCode::Journal, format!("journal JSON error: {error}"))
}

#[cfg(test)]
#[path = "store_ut.rs"]
mod tests;

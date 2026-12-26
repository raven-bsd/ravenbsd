// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Durable CMDB store for declared asset metadata and observed snapshot history.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use raven_setup::wire::{ErrorCode, ProtocolError};

use super::asset::AssetMetadata;
use super::model::{
    CmdbDiff, CmdbHistory, CmdbHistoryEntry, CmdbInventory, HISTORY_VERSION, MAX_HISTORY_ENTRIES,
};

/// Asset metadata path relative to the filesystem root.
pub const ASSET_PATH: &str = "etc/raven/cmdb.toml";
/// Snapshot history path relative to the filesystem root.
pub const HISTORY_PATH: &str = "var/db/raven/cmdb-history.json";

/// File-backed CMDB asset and history store.
#[derive(Clone, Debug)]
pub struct CmdbStore {
    root: PathBuf,
}

impl CmdbStore {
    /// Store rooted at `/`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/"),
        }
    }

    /// Store rooted at an alternate directory for tests and image assembly.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Absolute asset file path under this store root.
    #[must_use]
    pub fn asset_path(&self) -> PathBuf {
        self.root.join(ASSET_PATH)
    }

    /// Absolute history file path under this store root.
    #[must_use]
    pub fn history_path(&self) -> PathBuf {
        self.root.join(HISTORY_PATH)
    }

    /// Read declared asset metadata; a missing file means all fields are empty.
    pub fn read_asset(&self) -> Result<AssetMetadata, ProtocolError> {
        let path = self.asset_path();
        match read_optional_text(&path, ErrorCode::Unavailable)? {
            Some(text) => AssetMetadata::parse_toml(&text),
            None => Ok(AssetMetadata::default()),
        }
    }

    /// Write normalized declared asset metadata atomically.
    pub fn write_asset(&self, asset: &AssetMetadata) -> Result<(), ProtocolError> {
        let text = asset.render_toml()?;
        write_atomic(&self.asset_path(), Some(text.as_bytes()), ErrorCode::Apply)
    }

    /// Read the snapshot baseline and history; a missing file means no baseline yet.
    pub fn read_history(&self) -> Result<CmdbHistory, ProtocolError> {
        let path = self.history_path();
        let Some(text) = read_optional_text(&path, ErrorCode::Unavailable)? else {
            return Ok(CmdbHistory::default());
        };
        let history: CmdbHistory = serde_json::from_str(&text).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("invalid CMDB history {}: {error}", path.display()),
            )
        })?;
        if history.version != HISTORY_VERSION {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!(
                    "unsupported CMDB history version {} in {}",
                    history.version,
                    path.display()
                ),
            ));
        }
        Ok(history)
    }

    /// Write snapshot baseline and history atomically.
    pub fn write_history(&self, history: &CmdbHistory) -> Result<(), ProtocolError> {
        let text = serde_json::to_string_pretty(history).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Operation,
                format!("cannot encode CMDB history: {error}"),
            )
        })?;
        write_atomic(
            &self.history_path(),
            Some(format!("{text}\n").as_bytes()),
            ErrorCode::Apply,
        )
    }

    /// Compare current inventory with the recorded baseline.
    pub fn pending(
        &self,
        inventory: &CmdbInventory,
    ) -> Result<(CmdbDiff, CmdbHistory), ProtocolError> {
        let history = self.read_history()?;
        let current = inventory.snapshot().finish();
        let diff = CmdbDiff::between(history.baseline.as_ref(), &current);
        Ok((diff, history))
    }

    /// Record a new baseline snapshot, appending a history entry when CIs changed.
    pub fn record_snapshot(
        &self,
        inventory: &CmdbInventory,
        recorded_at: &str,
    ) -> Result<(CmdbDiff, CmdbHistory), ProtocolError> {
        let mut history = self.read_history()?;
        let mut snapshot = inventory.snapshot().finish();
        snapshot.recorded_at = recorded_at.to_owned();
        let diff = CmdbDiff::between(history.baseline.as_ref(), &snapshot);
        let first_baseline = history.baseline.is_none();
        history.version = HISTORY_VERSION;
        if first_baseline {
            history.baseline = Some(snapshot);
            history.entries.push(CmdbHistoryEntry {
                recorded_at: recorded_at.to_owned(),
                changes: Vec::new(),
            });
        } else if !diff.is_empty() {
            history.baseline = Some(snapshot);
            history.entries.push(CmdbHistoryEntry {
                recorded_at: recorded_at.to_owned(),
                changes: diff.changes.clone(),
            });
            if history.entries.len() > MAX_HISTORY_ENTRIES {
                let excess = history.entries.len() - MAX_HISTORY_ENTRIES;
                history.entries.drain(..excess);
            }
        } else {
            history.baseline = Some(snapshot);
        }
        self.write_history(&history)?;
        Ok((diff, history))
    }

    /// Capture raw asset and history file contents for transaction compensation.
    pub fn snapshot_files(&self) -> Result<Value, ProtocolError> {
        let asset = read_optional_text(&self.asset_path(), ErrorCode::Rollback)?;
        let history = read_optional_text(&self.history_path(), ErrorCode::Rollback)?;
        Ok(json!({"asset": asset, "history": history}))
    }

    /// Restore raw asset and history file contents captured by [`Self::snapshot_files`].
    pub fn restore_files(&self, snapshot: &Value) -> Result<(), ProtocolError> {
        let object = snapshot.as_object().ok_or_else(|| {
            ProtocolError::new(ErrorCode::Rollback, "CMDB store snapshot must be an object")
        })?;
        let restore = |key: &str, path: &Path| -> Result<(), ProtocolError> {
            match object.get(key) {
                None => Ok(()),
                Some(Value::String(text)) => {
                    write_atomic(path, Some(text.as_bytes()), ErrorCode::Rollback)
                }
                Some(Value::Null) => write_atomic(path, None, ErrorCode::Rollback),
                Some(_) => Err(ProtocolError::new(
                    ErrorCode::Rollback,
                    format!("CMDB store snapshot `{key}` must be text or null"),
                )),
            }
        };
        restore("asset", &self.asset_path())?;
        restore("history", &self.history_path())
    }
}

impl Default for CmdbStore {
    fn default() -> Self {
        Self::new()
    }
}

fn read_optional_text(path: &Path, code: ErrorCode) -> Result<Option<String>, ProtocolError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ProtocolError::new(
            code,
            format!("cannot read {}: {error}", path.display()),
        )),
    }
}

fn write_atomic(path: &Path, bytes: Option<&[u8]>, code: ErrorCode) -> Result<(), ProtocolError> {
    let Some(bytes) = bytes else {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(ProtocolError::new(
                code,
                format!("cannot remove {}: {error}", path.display()),
            )),
        };
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            ProtocolError::new(code, format!("cannot create {}: {error}", parent.display()))
        })?;
    }
    let temp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("cmdb"),
        std::process::id()
    ));
    let result = (|| -> Result<(), ProtocolError> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temp)
            .map_err(|error| {
                ProtocolError::new(code, format!("cannot open {}: {error}", temp.display()))
            })?;
        file.write_all(bytes).map_err(|error| {
            ProtocolError::new(code, format!("cannot write {}: {error}", temp.display()))
        })?;
        file.sync_all().map_err(|error| {
            ProtocolError::new(code, format!("cannot sync {}: {error}", temp.display()))
        })?;
        drop(file);
        std::fs::rename(&temp, path).map_err(|error| {
            ProtocolError::new(code, format!("cannot replace {}: {error}", path.display()))
        })?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
#[path = "store_ut.rs"]
mod tests;

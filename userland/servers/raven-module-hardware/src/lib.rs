// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup Hardware class module: host CMDB inventory, relationships, asset metadata and
//! snapshot change history.

pub mod asset;
pub mod collect;
pub mod manifest;
pub mod model;
pub mod module;
pub mod store;
mod views;

pub use asset::AssetMetadata;
pub use collect::LiveHardwareBackend;
pub use manifest::manifest;
pub use model::{
    Ci, CiAttribute, CmdbChange, CmdbDiff, CmdbHistory, CmdbHistoryEntry, CmdbInventory,
    CmdbRelationship, CmdbSnapshot, SourceStatus,
};
pub use module::{HardwareBackend, HardwareModule};
pub use store::CmdbStore;

/// Backward-compatible alias for the observed CMDB inventory.
pub type HardwareInventory = CmdbInventory;

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup Storage class module over blockd, vfsd, `/etc/mounts` and UFS format tools.

pub mod manifest;
pub mod module;

pub use manifest::manifest;
pub use module::{
    BlockDevice, LiveStorageBackend, MountEntry, PartitionInfo, StorageBackend, StorageInventory,
    StorageModule,
};

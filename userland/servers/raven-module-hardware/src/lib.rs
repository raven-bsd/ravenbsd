// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup Hardware class module for observed device and driver inventory.

pub mod manifest;
pub mod module;

pub use manifest::manifest;
pub use module::{
    DeviceEntry, DriverEntry, HardwareBackend, HardwareInventory, HardwareModule,
    LiveHardwareBackend,
};

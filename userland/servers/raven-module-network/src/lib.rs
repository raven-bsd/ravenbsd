// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup Network class module with one shared configuration draft for all Network pages.

pub mod live;
pub mod manifest;
pub mod module;
pub mod wifi;

pub use live::{InterfaceStatus, LiveState, RouteStatus};
pub use manifest::manifest;
pub use module::{LiveNetworkBackend, NetworkBackend, NetworkModule};
pub use wifi::{WifiNetwork, WifiStatus};

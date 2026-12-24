// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup System class module: sysd-backed system information and hostname management.

pub mod manifest;
pub mod module;

pub use manifest::manifest;
pub use module::{LiveSystemBackend, SystemBackend, SystemInfo, SystemModule};

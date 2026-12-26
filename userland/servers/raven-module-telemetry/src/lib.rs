// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup Telemetry class module for system logging and log rotation.

pub mod manifest;
pub mod module;

pub use manifest::manifest;
pub use module::{
    LiveTelemetryBackend, LogFileStatus, LogService, MachineProfile, RotationSettings,
    TelemetryBackend, TelemetryModule, TelemetryStatus, suggest_rotation,
};

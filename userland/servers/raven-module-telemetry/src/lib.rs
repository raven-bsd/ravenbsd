// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup Telemetry class module backed by logd/syslogd service configuration.

pub mod manifest;
pub mod module;

pub use manifest::manifest;
pub use module::{
    LiveTelemetryBackend, LogService, TelemetryBackend, TelemetryModule, TelemetryStatus,
};

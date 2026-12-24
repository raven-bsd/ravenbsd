// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup Services class module backed by svcd's `svc:` scheme and service manifests.

pub mod manifest;
pub mod module;

pub use manifest::manifest;
pub use module::{
    LiveServicesBackend, ServiceAction, ServiceInfo, ServicesBackend, ServicesModule,
};

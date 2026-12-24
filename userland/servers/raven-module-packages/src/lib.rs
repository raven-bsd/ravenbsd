// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup Packages class module over the RPX inspection/plan/apply/checkpoint contract.

pub mod manifest;
pub mod module;

pub use manifest::manifest;
pub use module::{
    GenerationInfo, LivePackagesBackend, ModuleProjection, PackageInfo, PackageRequest,
    PackagesBackend, PackagesModule, PackagesState, RepositoryInfo,
};

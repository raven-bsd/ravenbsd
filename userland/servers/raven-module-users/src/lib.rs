// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup Users & Groups class module backed by the files account database.

pub mod manifest;
pub mod module;

pub use manifest::manifest;
pub use module::{
    GroupSummary, LiveUsersBackend, UserSummary, UsersBackend, UsersModule, UsersState,
};

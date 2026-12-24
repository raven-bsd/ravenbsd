// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Trusted caller identity, capability policy, audit attribution and secret redaction.

pub mod audit;
pub mod credentials;
pub mod policy;
pub mod redact;

pub use audit::{AuditLog, AuditRecord};
pub use credentials::{hash_password, verify_password};
pub use policy::{Caller, Grant, Permission, Policy};
pub use redact::{redact_error, redact_sensitive};

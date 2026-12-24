// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Versioned JSON wire protocol for Raven Setup.
//!
//! The wire model is the normative contract in
//! `architecture/raven-setup/spec/protocol.md` and
//! `architecture/raven-setup/spec/transactions.md` of `ravenbsd-prjmgmt`. This crate is
//! intentionally independent of the `raven-setup` control plane so executable module packages and
//! frontends can share the protocol types without linking control-plane internals.
//!
//! Every message is a UTF-8 JSON envelope carrying the protocol family name, selected version,
//! correlation id and either a request, a success result or a typed error. Unknown optional fields
//! are ignored for minor-version compatibility; messages with an incompatible protocol or version
//! are rejected with [`ErrorCode::Proto`] before their body fields are interpreted.

#![forbid(unsafe_code)]

pub mod envelope;
pub mod error;
pub mod features;
pub mod messages;
pub mod model;
pub mod version;

pub use envelope::{Message, Method, RequestEnvelope, ResponseBody, ResponseEnvelope};
pub use error::{ErrorCode, ProtocolError};
pub use features::FeatureSet;
pub use messages::*;
pub use model::*;
pub use version::{
    PROTOCOL_MAJOR, PROTOCOL_MINOR, PROTOCOL_NAME, ProtocolRange, ProtocolVersion, negotiate,
};

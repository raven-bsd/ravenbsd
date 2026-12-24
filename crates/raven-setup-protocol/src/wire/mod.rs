// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Wire primitives: versions, errors, features, methods, envelopes and the handshake.

mod envelope;
mod error;
mod features;
mod hello;
mod method;
mod version;

pub use envelope::{Empty, Message, RequestEnvelope, ResponseBody, ResponseEnvelope};
pub use error::{ErrorCode, ProtocolError};
pub use features::FeatureSet;
pub use hello::{HelloParams, HelloResult};
pub use method::Method;
pub use version::{
    PROTOCOL_MAJOR, PROTOCOL_MINOR, PROTOCOL_NAME, ProtocolRange, ProtocolVersion, negotiate,
};

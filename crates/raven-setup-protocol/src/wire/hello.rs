// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The `hello` handshake parameters and result.

use serde::{Deserialize, Serialize};

use super::features::FeatureSet;
use super::version::{ProtocolRange, ProtocolVersion};

/// Parameters of `hello`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloParams {
    /// Protocol range offered by the sender.
    pub protocol_range: ProtocolRange,
    /// Presentation/protocol features supported by a frontend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_features: Option<FeatureSet>,
}

/// Result of `hello`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloResult {
    /// Selected highest common protocol version.
    pub protocol: ProtocolVersion,
    /// Optional protocol features advertised by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<FeatureSet>,
    /// Server identifier/version description.
    pub server: String,
}

#[cfg(test)]
#[path = "hello_ut.rs"]
mod tests;

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Protocol family name, version values and range negotiation.

use core::fmt;
use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, ProtocolError};

/// Protocol family name carried in every request and response envelope.
pub const PROTOCOL_NAME: &str = "raven-setup";

/// Major protocol version implemented by this crate. Incompatible message-shape changes
/// increment this value.
pub const PROTOCOL_MAJOR: u16 = 1;

/// Minor protocol version implemented by this crate. Backwards-compatible additions increment
/// this value.
pub const PROTOCOL_MINOR: u16 = 0;

/// A protocol major/minor version pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProtocolVersion {
    /// Incompatible schema generation.
    pub major: u16,
    /// Backwards-compatible feature generation within a major version.
    pub minor: u16,
}

impl ProtocolVersion {
    /// The protocol version implemented by this crate.
    pub const CURRENT: Self = Self::new(PROTOCOL_MAJOR, PROTOCOL_MINOR);

    /// Construct a version pair.
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}", self.major, self.minor)
    }
}

/// An inclusive range of compatible protocol versions within one major version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolRange {
    /// Lowest supported version.
    pub min: ProtocolVersion,
    /// Highest supported version.
    pub max: ProtocolVersion,
}

impl ProtocolRange {
    /// The range implemented by this crate at this revision.
    pub const CURRENT: Self = Self::single(ProtocolVersion::CURRENT);

    /// Construct a range from its inclusive bounds.
    pub const fn new(min: ProtocolVersion, max: ProtocolVersion) -> Self {
        Self { min, max }
    }

    /// Construct a range containing exactly one version.
    pub const fn single(version: ProtocolVersion) -> Self {
        Self {
            min: version,
            max: version,
        }
    }

    /// Reject malformed ranges that cross major versions or reverse their bounds.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.min.major != self.max.major {
            return Err(ProtocolError::new(
                ErrorCode::Proto,
                format!(
                    "protocol range {}..{} crosses major versions",
                    self.min, self.max
                ),
            ));
        }
        if self.min.minor > self.max.minor {
            return Err(ProtocolError::new(
                ErrorCode::Proto,
                format!(
                    "protocol range minimum {} exceeds maximum {}",
                    self.min, self.max
                ),
            ));
        }
        Ok(())
    }

    /// Whether `version` is inside this valid range.
    pub fn contains(&self, version: ProtocolVersion) -> bool {
        self.validate().is_ok()
            && version.major == self.min.major
            && version.minor >= self.min.minor
            && version.minor <= self.max.minor
    }
}

/// Select the highest common `(major, minor)` version from two protocol ranges.
///
/// Both ranges must be valid and share a major version; otherwise the result is
/// [`ErrorCode::Proto`].
pub fn negotiate(
    local: &ProtocolRange,
    remote: &ProtocolRange,
) -> Result<ProtocolVersion, ProtocolError> {
    local.validate()?;
    remote.validate()?;
    if local.min.major != remote.min.major {
        return Err(ProtocolError::new(
            ErrorCode::Proto,
            format!(
                "no common protocol major: local {}..{}, remote {}..{}",
                local.min, local.max, remote.min, remote.max
            ),
        ));
    }
    let low = local.min.minor.max(remote.min.minor);
    let high = local.max.minor.min(remote.max.minor);
    if low > high {
        return Err(ProtocolError::new(
            ErrorCode::Proto,
            format!(
                "no common protocol minor in major {}: local {}..{}, remote {}..{}",
                local.min.major, local.min, local.max, remote.min, remote.max
            ),
        ));
    }
    Ok(ProtocolVersion::new(local.min.major, high))
}

#[cfg(test)]
#[path = "version_ut.rs"]
mod tests;

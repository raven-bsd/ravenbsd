// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Thin reuse of the existing `raven-auth` password hashing/verification interface.

use crate::wire::{ErrorCode, ProtocolError};

/// Hash a password with the existing `raven-auth` SHA-512-crypt interface.
pub fn hash_password(password: &str, salt: &[u8]) -> Result<String, ProtocolError> {
    raven_auth::hash_password(password, salt).map_err(|error| {
        ProtocolError::new(
            ErrorCode::Usage,
            format!("password hashing failed: {error:?}"),
        )
    })
}

/// Verify a password against a `$6$` shadow hash using `raven-auth`.
pub fn verify_password(password: &str, hash: &str) -> bool {
    raven_auth::verify_password(password, hash)
}

#[cfg(test)]
#[path = "credentials_ut.rs"]
mod tests;

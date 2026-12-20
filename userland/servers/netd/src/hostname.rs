// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Publish the single hostname loaded at startup, independently of packet rate.

use raven_abi::errno::Errno;

#[derive(Default)]
pub(crate) enum Hostname {
    #[default]
    Pending,
    Retry {
        at_ms: i64,
        delay_ms: i64,
    },
    Finished,
}

impl Hostname {
    /// Return the final result once. A missing provider can appear later; use
    /// existing network wakeups to retry without adding a timer or blocking DHCP.
    pub(crate) fn apply(
        &mut self,
        now_ms: i64,
        name: &str,
        write: impl FnOnce(&[u8]) -> Result<usize, Errno>,
    ) -> Option<Result<(), Errno>> {
        let delay_ms = match *self {
            Self::Pending => 1_000,
            Self::Retry { at_ms, .. } if now_ms < at_ms => return None,
            Self::Retry { delay_ms, .. } => (delay_ms * 2).min(60_000),
            Self::Finished => return None,
        };
        let result = match write(name.as_bytes()) {
            Ok(len) if len == name.len() => Ok(()),
            Err(error @ (Errno::EACCES | Errno::EPERM | Errno::EINVAL)) => Err(error),
            // sysd replaces the entire value; never send just a short write's suffix.
            Ok(_) | Err(_) => {
                *self = Self::Retry {
                    at_ms: now_ms.saturating_add(delay_ms),
                    delay_ms,
                };
                return None;
            }
        };
        *self = Self::Finished;
        Some(result)
    }
}

#[cfg(test)]
#[path = "hostname_ut.rs"]
mod hostname_ut;

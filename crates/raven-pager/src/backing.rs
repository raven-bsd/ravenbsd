// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Managed file-backing identity and lease model for the R06 cut.
//!
//! This is the pure, host-testable half of `tickets/CONTRACTS-R06-ADDENDUM.md`: a provider
//! instance is a checked nonzero identity, a `FileKey` binds provider + inode + nonzero
//! incarnation, and a `FileBacking` carries the published size/sequence and exactly one lease.
//! The provider integration (grant relay, page operations and the kernel mapping) uses this
//! model; a generic pager object handle is not an identity.

/// Checked provider-instance identity. A restart is a new instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProviderId(u64);

impl ProviderId {
    /// Build a provider identity; zero is reserved.
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 { None } else { Some(Self(raw)) }
    }

    /// The raw identity.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Provider-local inode and nonzero incarnation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileKey {
    /// Registered provider instance.
    pub provider: ProviderId,
    /// Provider-local inode.
    pub ino: u64,
    /// Checked nonzero incarnation reserved on the first pin of a live inode.
    pub incarnation: u64,
}

impl FileKey {
    /// Build a file key; an incarnation must be nonzero.
    pub const fn new(provider: ProviderId, ino: u64, incarnation: u64) -> Option<Self> {
        if incarnation == 0 {
            None
        } else {
            Some(Self {
                provider,
                ino,
                incarnation,
            })
        }
    }
}

/// One exact pager lease token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseToken(u64);

impl LeaseToken {
    /// Build a lease token; zero is reserved.
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 { None } else { Some(Self(raw)) }
    }

    /// The raw token.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Lifecycle of a mount/backing lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseState {
    /// New work may begin.
    Routable,
    /// No new work; release is waiting for earlier work to retire.
    Closing,
    /// The lease and backing are gone.
    Removed,
}

/// Why a backing operation was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackingError {
    /// The key, incarnation or published sequence is not the live one.
    Stale,
    /// The key is draining; retry after the release is acknowledged.
    Draining,
    /// The backing was already removed.
    Removed,
    /// Earlier work is still in flight; release must be deferred.
    Busy,
    /// The release token is not this backing's lease.
    WrongLease,
}

/// One live backing and its lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileBacking {
    key: FileKey,
    size: u64,
    seq: u64,
    lease: LeaseToken,
    state: LeaseState,
    in_flight: u32,
}

impl FileBacking {
    /// Create a routable backing with one lease.
    pub const fn new(key: FileKey, size: u64, seq: u64, lease: LeaseToken) -> Self {
        Self {
            key,
            size,
            seq,
            lease,
            state: LeaseState::Routable,
            in_flight: 0,
        }
    }

    /// The live identity.
    pub const fn key(&self) -> FileKey {
        self.key
    }

    /// Published content size.
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// Published content sequence.
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// Lease lifecycle.
    pub const fn state(&self) -> LeaseState {
        self.state
    }

    /// Number of page operations admitted against this backing.
    pub const fn in_flight(&self) -> u32 {
        self.in_flight
    }

    /// Admit one operation for the exact key and sequence.
    pub fn begin(&mut self, key: FileKey, seq: u64) -> Result<(), BackingError> {
        match self.state {
            LeaseState::Removed => return Err(BackingError::Removed),
            LeaseState::Closing => return Err(BackingError::Draining),
            LeaseState::Routable => {}
        }
        if key != self.key || seq != self.seq {
            return Err(BackingError::Stale);
        }
        self.in_flight = self.in_flight.saturating_add(1);
        Ok(())
    }

    /// Retire one admitted operation.
    pub fn finish(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
    }

    /// Stop admitting new work; earlier work keeps its count until `finish`.
    pub fn close(&mut self) -> Result<(), BackingError> {
        match self.state {
            LeaseState::Removed => Err(BackingError::Removed),
            LeaseState::Closing => Ok(()),
            LeaseState::Routable => {
                self.state = LeaseState::Closing;
                Ok(())
            }
        }
    }

    /// Remove the exact lease after all earlier work retired.
    pub fn release(&mut self, lease: LeaseToken) -> Result<(), BackingError> {
        if lease != self.lease {
            return Err(BackingError::WrongLease);
        }
        match self.state {
            LeaseState::Removed => Err(BackingError::Removed),
            LeaseState::Routable => Err(BackingError::Busy),
            LeaseState::Closing if self.in_flight != 0 => Err(BackingError::Busy),
            LeaseState::Closing => {
                self.state = LeaseState::Removed;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
#[path = "backing_ut.rs"]
mod tests;

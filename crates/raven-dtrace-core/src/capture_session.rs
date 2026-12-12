// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Serialized capture owner/lease policy, independent of kernel locks and usercopy.

/// Administrative owner, never a user-selectable boot owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// Full boot-local kernel process identity.
    Process(u64),
    /// Opt-in kernel boot collector.
    Kernel,
}

/// Captures select one process or registered owner, never a wildcard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// PID and direct-child option.
    Pid(u64, bool),
    /// Role and resolved PID; registry lookup happens outside this policy.
    Service(u8, u64),
    /// Storage-only boot preset.
    Boot,
}

/// Required transition precondition was not met.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A bank reservation or export is still in use.
    Busy,
    /// Invalid owner, target or duration.
    Invalid,
    /// Effective root permission or ownership failed.
    Permission,
    /// Capture generation no longer matches.
    Stale,
    /// All unique IDs have been used.
    Exhausted,
    /// Publishers have not yet left after admission closed.
    Quiescing,
}

/// Lease state, exposed only by a serialized controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Accepting new events up to the deadline.
    Armed,
    /// Admission closed; not yet safe to reset.
    Closing,
    /// Publishers quiesced; counters can be final.
    Sealed,
}

/// Scalar reservation, without process/thread/request references.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reservation {
    /// Boot-local positive capture generation.
    pub generation: u64,
    /// Administrative owner.
    pub owner: Owner,
    /// Captured process or storage preset.
    pub target: Target,
    /// Lease beginning.
    pub start_ns: u64,
    /// Immutable lease end.
    pub deadline_ns: u64,
    /// Effective event cutoff; absent until quiescent.
    pub cut_ns: Option<u64>,
    /// Admission/retention state.
    pub state: State,
    /// Serializes read-copyout accounting outside the consumer lock.
    pub export_in_progress: bool,
}

/// Pure serialized policy. Kernel code owns locking, authorization and quiescence.
#[derive(Default)]
pub struct Session {
    next: u64,
    current: Option<Reservation>,
}

impl Session {
    /// Create an idle session without allocating.
    pub const fn new() -> Self {
        Self {
            next: 0,
            current: None,
        }
    }

    /// Inspect state; never exposes records.
    #[must_use]
    pub fn current(&self) -> Option<Reservation> {
        self.current
    }

    /// Begin on a free, quiescent bank after validating registry/legacy exclusion.
    pub fn begin(
        &mut self,
        owner: Owner,
        target: Target,
        now: u64,
        duration_ms: u64,
    ) -> Result<u64, Error> {
        if !(100..=60_000).contains(&duration_ms) || !valid_target(owner, target) {
            return Err(Error::Invalid);
        }
        let deadline_ns = duration_ms
            .checked_mul(1_000_000)
            .and_then(|duration| now.checked_add(duration))
            .ok_or(Error::Invalid)?;
        if self.current.is_some() {
            return Err(Error::Busy);
        }
        let generation = self
            .next
            .checked_add(1)
            .filter(|value| *value <= i64::MAX as u64)
            .ok_or(Error::Exhausted)?;
        self.current = Some(Reservation {
            generation,
            owner,
            target,
            start_ns: now,
            deadline_ns,
            cut_ns: None,
            state: State::Armed,
            export_in_progress: false,
        });
        self.next = generation;
        Ok(generation)
    }

    /// Check root and the full process owner before a control/data operation.
    pub fn authorize(&self, pid: u64, root: bool, generation: u64) -> Result<Reservation, Error> {
        if !root {
            return Err(Error::Permission);
        }
        let reservation = self.current.ok_or(Error::Stale)?;
        if reservation.owner != Owner::Process(pid) {
            return Err(Error::Permission);
        }
        if reservation.generation != generation {
            return Err(Error::Stale);
        }
        Ok(reservation)
    }

    /// Reserve one copyout; does not hold a lock across the actual copy.
    pub fn start_export(&mut self, generation: u64) -> Result<(), Error> {
        let current = self.reservation(generation)?;
        if current.export_in_progress {
            return Err(Error::Busy);
        }
        current.export_in_progress = true;
        Ok(())
    }

    /// Acknowledge copyout only in the same reservation.
    pub fn finish_export(&mut self, generation: u64) -> Result<(), Error> {
        let current = self.reservation(generation)?;
        if !current.export_in_progress {
            return Err(Error::Stale);
        }
        current.export_in_progress = false;
        Ok(())
    }

    /// Close event admission; repeated calls are harmless.
    pub fn close(&mut self, generation: u64) -> Result<(), Error> {
        let current = self.reservation(generation)?;
        if current.state == State::Armed {
            current.state = State::Closing;
        }
        Ok(())
    }

    /// Publish final cutoff only after the external writer gate is quiescent.
    pub fn seal(&mut self, generation: u64, now: u64, quiescent: bool) -> Result<(), Error> {
        let current = self.reservation(generation)?;
        if current.state == State::Armed {
            return Err(Error::Busy);
        }
        if !quiescent {
            return Err(Error::Quiescing);
        }
        if now < current.start_ns {
            return Err(Error::Invalid);
        }
        if current.cut_ns.is_none() {
            current.cut_ns = Some(now.min(current.deadline_ns));
        }
        current.state = State::Sealed;
        Ok(())
    }

    /// Test the owner-death, privilege-loss or deadline grace policy.
    /// Owner facts must be sampled outside locks and rechecked for this generation.
    #[must_use]
    pub fn reclaimable(&self, generation: u64, now: u64, alive: bool, root: bool) -> bool {
        self.current.is_some_and(|current| {
            current.generation == generation
                && matches!(current.owner, Owner::Process(_))
                && (!alive
                    || !root
                    || current
                        .deadline_ns
                        .checked_add(6_000_000_000)
                        .is_some_and(|grace| now >= grace))
        })
    }

    /// Release only a sealed bank; abandoning an export requires explicit reclaim authority.
    pub fn end(&mut self, generation: u64, reclaim: bool) -> Result<(), Error> {
        let current = self.reservation(generation)?;
        if current.state != State::Sealed {
            return Err(Error::Quiescing);
        }
        if current.export_in_progress && !reclaim {
            return Err(Error::Busy);
        }
        self.current = None;
        Ok(())
    }

    fn reservation(&mut self, generation: u64) -> Result<&mut Reservation, Error> {
        self.current
            .as_mut()
            .filter(|current| current.generation == generation)
            .ok_or(Error::Stale)
    }
}

fn valid_target(owner: Owner, target: Target) -> bool {
    match (owner, target) {
        (Owner::Kernel, Target::Boot) => true,
        (Owner::Process(pid), Target::Pid(target, _)) => pid != 0 && target != 0 && target != pid,
        (Owner::Process(pid), Target::Service(role, target)) => {
            pid != 0 && target != 0 && target != pid && (1..=5).contains(&role)
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "capture_session_ut.rs"]
mod tests;

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Per-session login name (`p_session->s_login` in NetBSD `sys/sys/proc.h`).
//!
//! NetBSD `struct session` carries `s_login[MAXLOGNAME]`, a `S_LOGIN_SET`
//! flag and the session id. Raven keys the same state by `ProcessIds.sid`:
//! every process of a session sees the same entry, `fork` keeps the sid and
//! `setsid` creates a fresh entry. `setlogin` is the only writer and the
//! kernel syscall requires effective root, exactly the NetBSD default
//! `secmodel_suser` answer for `KAUTH_PROCESS_SETID` and FreeBSD
//! `PRIV_PROC_SETLOGIN`.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::syscall::MAXLOGNAME;
use spin::Mutex;

/// One session's login state.
#[derive(Clone, Copy)]
pub struct Session {
    login: [u8; MAXLOGNAME],
    login_set: bool,
}

impl Session {
    const fn new() -> Self {
        Self {
            login: [0; MAXLOGNAME],
            login_set: false,
        }
    }

    /// The stored name, without the NUL terminator.
    pub fn name(&self) -> &[u8] {
        let length = self
            .login
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(self.login.len());
        self.login.get(..length).unwrap_or(&[])
    }

    /// Whether `setlogin` has run for this session.
    #[cfg(test)]
    pub fn is_set(&self) -> bool {
        self.login_set
    }
}

static SESSIONS: Mutex<BTreeMap<u64, Session>> = Mutex::new(BTreeMap::new());

/// Create (or reset) the entry of a new session.
pub fn create(sid: u64) {
    SESSIONS.lock().insert(sid, Session::new());
}

/// `sys___setlogin`: store `name` in session `sid`.
///
/// The length is bounded by `MAXLOGNAME` including the NUL, so a 16-byte name
/// is the longest accepted value.
pub fn set_login(sid: u64, name: &[u8]) -> Result<(), Errno> {
    if name.len() >= MAXLOGNAME {
        return Err(Errno::EINVAL);
    }
    let mut sessions = SESSIONS.lock();
    let session = sessions.entry(sid).or_insert_with(Session::new);
    session.login.fill(0);
    session
        .login
        .get_mut(..name.len())
        .ok_or(Errno::EINVAL)?
        .copy_from_slice(name);
    session.login_set = true;
    Ok(())
}

/// The login name of session `sid` (empty before `setlogin`).
pub fn login(sid: u64) -> Vec<u8> {
    SESSIONS
        .lock()
        .get(&sid)
        .filter(|session| session.login_set)
        .map(|session| session.name().to_vec())
        .unwrap_or_default()
}

/// The login state of session `sid`, if it exists.
#[cfg(test)]
pub fn state(sid: u64) -> Option<Session> {
    SESSIONS.lock().get(&sid).copied()
}

/// Drop a session when its last process exits.
///
/// NetBSD keeps `s_login` until the session loses its last process, not when the
/// leader exits. `exiting` is excluded from the holder scan; a surviving child,
/// sibling or zombie still holding the sid keeps the name. With no live holder the
/// entry is removed, and the next `setsid` creates it again from scratch.
pub fn release(sid: u64, exiting: u64) {
    let holders: Vec<(u64, u64, bool)> = {
        let registry = super::PID_REGISTRY.lock();
        registry
            .values()
            .filter_map(|weak| weak.upgrade())
            .map(|process| {
                let ids = *process.ids.lock();
                (
                    process.id,
                    ids.sid,
                    !process.exiting.load(core::sync::atomic::Ordering::Acquire),
                )
            })
            .collect()
    };
    if let Some(process) = super::lookup_pid(exiting) {
        process.note_release_examined(u32::try_from(holders.len()).unwrap_or(u32::MAX));
    }
    if keep_for_survivor(sid, exiting, &holders) {
        return;
    }
    let _ = SESSIONS.lock().remove(&sid);
}

/// The donor session-count rule: another live process still holds `sid`.
pub(crate) fn keep_for_survivor(sid: u64, exiting: u64, holders: &[(u64, u64, bool)]) -> bool {
    holders
        .iter()
        .any(|(pid, holder_sid, live)| *pid != exiting && *holder_sid == sid && *live)
}

/// Move process `pid` out of `old_sid` into `new_sid`.
///
/// NetBSD `proc_enterpgrp` (`sys/kern/kern_proc.c`) and FreeBSD
/// `enterpgrp`/`doenterpgrp` (`sys/kern/kern_proc.c`) move the process to the new
/// pgrp/session and drop its reference on the old one; the old session is freed when
/// its last member leaves. The new session starts with an empty login name: the
/// donors copy the parent's name, the Raven profile deliberately does not.
pub fn move_process(old_sid: u64, new_sid: u64, pid: u64) {
    create(new_sid);
    if old_sid != new_sid {
        release(old_sid, pid);
    }
}

/// Remove a session entry (tests and teardown diagnostics).
#[cfg(test)]
pub fn remove(sid: u64) {
    let _ = SESSIONS.lock().remove(&sid);
}

#[cfg(test)]
#[path = "session_ut.rs"]
mod tests;

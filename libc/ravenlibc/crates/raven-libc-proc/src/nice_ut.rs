// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for `nice`.

use super::*;

use crate::backend::ProcBackend;
use crate::errors::ENOSYS;
use crate::local_backend::LocalBackend;
use crate::syscall_backend::{CredInfo, SelfInfo, Syscall, SyscallBackend};

struct Fake {
    old: i32,
    get_calls: usize,
    set_calls: usize,
    set_value: i32,
    get_error: Option<Errno>,
    set_error: Option<Errno>,
}

impl Fake {
    fn new(old: i32) -> Self {
        Self {
            old,
            get_calls: 0,
            set_calls: 0,
            set_value: 0,
            get_error: None,
            set_error: None,
        }
    }
}

impl PrioOps for Fake {
    fn getpriority(&mut self, _which: u32, _who: i32) -> Result<i32, Errno> {
        self.get_calls += 1;
        match self.get_error {
            Some(error) => Err(error),
            None => Ok(self.old),
        }
    }

    fn setpriority(&mut self, _which: u32, _who: i32, prio: i32) -> Result<(), Errno> {
        self.set_calls += 1;
        self.set_value = prio;
        match self.set_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

#[test]
fn nice_zero_returns_the_old_priority() {
    let mut ops = Fake::new(5);
    assert_eq!(nice(&mut ops, 0), Ok(5));
    assert_eq!(ops.get_calls, 1);
    assert_eq!(ops.set_value, 5);
}

#[test]
fn a_positive_increment_is_added() {
    let mut ops = Fake::new(5);
    assert_eq!(nice(&mut ops, 10), Ok(15));
    assert_eq!(ops.set_value, 15);
}

#[test]
fn the_upper_bound_is_clamped() {
    let mut ops = Fake::new(5);
    assert_eq!(nice(&mut ops, 40), Ok(19));
    assert_eq!(ops.get_calls, 0);
    assert_eq!(ops.set_value, 19);
}

#[test]
fn the_lower_bound_is_clamped() {
    let mut ops = Fake::new(5);
    assert_eq!(nice(&mut ops, -40), Ok(-20));
    assert_eq!(ops.get_calls, 0);
    assert_eq!(ops.set_value, -20);
}

#[test]
fn a_negative_increment_is_added_before_clamping() {
    let mut ops = Fake::new(5);
    assert_eq!(nice(&mut ops, -20), Ok(-15));
    assert_eq!(ops.set_value, -15);
}

#[test]
fn eacces_becomes_eperm() {
    let mut ops = Fake::new(0);
    ops.set_error = Some(EACCES);
    assert_eq!(nice(&mut ops, 0), Err(EPERM));
}

#[test]
fn other_set_errors_pass_through() {
    let mut ops = Fake::new(0);
    ops.set_error = Some(crate::errors::EINVAL);
    assert_eq!(nice(&mut ops, 0), Err(crate::errors::EINVAL));
}

#[test]
fn getpriority_errors_pass_through() {
    let mut ops = Fake::new(0);
    ops.get_error = Some(crate::errors::ESRCH);
    assert_eq!(nice(&mut ops, 0), Err(crate::errors::ESRCH));
    assert_eq!(ops.set_calls, 0);
}

/// A syscall seam with no priority operation.
struct NoPrioritySeam;

impl Syscall for NoPrioritySeam {
    fn self_info(&self) -> Result<SelfInfo, i32> {
        Err(i32::from(ENOSYS))
    }

    fn pid_info(&self, _pid: i32) -> Result<SelfInfo, i32> {
        Err(i32::from(ENOSYS))
    }

    fn cred_info(&self) -> Result<CredInfo, i32> {
        Err(i32::from(ENOSYS))
    }

    fn groups(&self, _out: &mut [u32]) -> Result<usize, i32> {
        Err(i32::from(ENOSYS))
    }

    fn setcred_ex(&self, _request: &crate::ids::SetCred) -> Result<(), i32> {
        Err(i32::from(ENOSYS))
    }

    fn setpgid(&self, _pid: i32, _pgid: i32) -> Result<(), i32> {
        Err(i32::from(ENOSYS))
    }

    fn setsid(&self) -> Result<i32, i32> {
        Err(i32::from(ENOSYS))
    }

    fn set_login(&self, _name: &[u8]) -> Result<(), i32> {
        Err(i32::from(ENOSYS))
    }

    fn get_login(&self, _out: &mut [u8]) -> Result<usize, i32> {
        Err(i32::from(ENOSYS))
    }
}

#[test]
fn priority_query_reads_the_target_or_fails() {
    // The syscall backend does not fabricate a value: with no priority seam it reports the
    // unsupported operation, and a platform that supplies the seam returns the stored value.
    let backend = SyscallBackend::new(NoPrioritySeam);
    assert_eq!(backend.prio(PRIO_PROCESS, 0, None), Err(ENOSYS));

    // The early fallback has no process table, so a query and an update both fail honestly.
    let fallback = LocalBackend::new(None);
    assert_eq!(fallback.prio(PRIO_PROCESS, 0, None), Err(ENOSYS));
    assert_eq!(fallback.prio(PRIO_PROCESS, 0, Some(5)), Err(ENOSYS));
}

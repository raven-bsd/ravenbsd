// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used
)]

//! The `system` shell adapter: descriptor and signal inheritance, and the parent state.

use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use raven_libc_abi::generated::signal::{
    SIG_BLOCK, SIG_SETMASK, SIG_UNBLOCK, SIGINT, SIGQUIT, SIGTERM, SIGUSR1,
};
use raven_libc_proc::backend::WaitResult;
use raven_libc_proc::errors::Errno as ProcErrno;
use raven_libc_proc::ids::SetCred;
use raven_libc_proc::request::{ExecRequest, FdMapEntry, ForkRequest, SpawnRequest};

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    Mask(i32, SigSet),
    Action(i32, Option<KernelSigAction>),
    Spawn,
    Wait,
}

struct FakeBackend {
    requests: RefCell<Vec<SpawnRequest>>,
    spawn_results: RefCell<Vec<Result<i32, ProcErrno>>>,
    status: i32,
    log: Rc<RefCell<Vec<Event>>>,
}

impl FakeBackend {
    fn new(log: Rc<RefCell<Vec<Event>>>) -> Self {
        Self {
            requests: RefCell::new(Vec::new()),
            spawn_results: RefCell::new(Vec::new()),
            status: 7 << 8,
            log,
        }
    }

    fn fail_next(&self, error: ProcErrno) {
        self.spawn_results.borrow_mut().push(Err(error));
    }

    fn last_request(&self) -> Option<SpawnRequest> {
        self.requests.borrow().last().cloned()
    }
}

impl ProcBackend for FakeBackend {
    fn getpid(&self) -> i32 {
        1
    }

    fn getppid(&self) -> i32 {
        0
    }

    fn getuid(&self) -> u32 {
        0
    }

    fn geteuid(&self) -> u32 {
        0
    }

    fn getgid(&self) -> u32 {
        0
    }

    fn getegid(&self) -> u32 {
        0
    }

    fn getpgid(&self, _pid: i32) -> Result<i32, ProcErrno> {
        Ok(1)
    }

    fn getsid(&self, _pid: i32) -> Result<i32, ProcErrno> {
        Ok(1)
    }

    fn getgroups(&self, _out: &mut [u32]) -> Result<usize, ProcErrno> {
        Ok(0)
    }

    fn spawn(&self, req: &SpawnRequest) -> Result<i32, ProcErrno> {
        self.log.borrow_mut().push(Event::Spawn);
        self.requests.borrow_mut().push(req.clone());
        let mut results = self.spawn_results.borrow_mut();
        if results.is_empty() {
            Ok(100)
        } else {
            results.remove(0)
        }
    }

    fn fork(&self, _req: &ForkRequest) -> Result<i32, ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn exec(&self, _req: &ExecRequest) -> ProcErrno {
        raven_libc_proc::errors::ENOSYS
    }

    fn wait(&self, _idtype: u32, id: i64, _options: u32) -> Result<WaitResult, ProcErrno> {
        self.log.borrow_mut().push(Event::Wait);
        Ok(WaitResult {
            pid: id as i32,
            status: self.status,
            siginfo: [0; 128],
            rusage: [0; 144],
        })
    }

    fn kill(&self, _pid: i64, _sig: u32, _queue_value: Option<u64>) -> Result<(), ProcErrno> {
        Err(raven_libc_proc::errors::ESRCH)
    }

    fn setpgid(&self, _pid: i32, _pgid: i32) -> Result<(), ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn setsid(&self) -> Result<i32, ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn setcred(&self, _req: &SetCred) -> Result<(), ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn rlimit(
        &self,
        _pid: i32,
        _resource: u32,
        _new: Option<(u64, u64)>,
    ) -> Result<(u64, u64), ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn rusage(&self, _who: i32) -> Result<[u8; 144], ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn prio(&self, _which: u32, _who: i32, _set: Option<i32>) -> Result<i32, ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn sched(
        &self,
        _op: u32,
        _pid: i32,
        _policy: i32,
        _param: [i32; 4],
    ) -> Result<(i32, [i32; 4]), ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn set_title(&self, _title: &[u8]) -> Result<(), ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn prctl(&self, _option: u32, _a: [u64; 4]) -> Result<i64, ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn login(&self, _set: Option<&[u8]>) -> Result<Vec<u8>, ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn pledge(&self, _promises: Option<&[u8]>, _exec: Option<&[u8]>) -> Result<(), ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }

    fn cap_enter(&self) -> Result<(), ProcErrno> {
        Err(raven_libc_proc::errors::ENOSYS)
    }
}

struct FakeProcess {
    table: Vec<FdEntry>,
    mask: SigSet,
    ignored: [u8; 128],
    actions: Vec<KernelSigAction>,
    log: Rc<RefCell<Vec<Event>>>,
}

impl FakeProcess {
    fn new(
        table: Vec<FdEntry>,
        mask: SigSet,
        ignored: [u8; 128],
        log: Rc<RefCell<Vec<Event>>>,
    ) -> Self {
        Self {
            table,
            mask,
            ignored,
            actions: vec![KernelSigAction::default(); 65],
            log,
        }
    }
}

impl SystemProcess for FakeProcess {
    fn fd_table(&mut self) -> Result<Vec<FdEntry>, Errno> {
        Ok(self.table.clone())
    }

    fn cwd(&mut self) -> Vec<u8> {
        b"/tmp".to_vec()
    }

    fn umask(&self) -> u32 {
        0o022
    }

    fn envp(&mut self) -> Result<Vec<Vec<u8>>, Errno> {
        Ok(Vec::new())
    }

    fn signal_state(&mut self) -> ([u8; 128], [u8; 128]) {
        (sigset_bytes(&self.mask), self.ignored)
    }

    fn sigprocmask(&mut self, how: i32, set: &SigSet) -> Result<SigSet, Errno> {
        let old = self.mask;
        self.log.borrow_mut().push(Event::Mask(how, *set));
        let requested = set.0[0];
        let mut word = self.mask.0[0];
        match how {
            SIG_BLOCK => word |= requested,
            SIG_UNBLOCK => word &= !requested,
            SIG_SETMASK => word = requested,
            _ => {}
        }
        let mut next = SigSet::empty();
        next.0[0] = word;
        self.mask = next;
        Ok(old)
    }

    fn sigaction(
        &mut self,
        signo: i32,
        action: Option<&KernelSigAction>,
    ) -> Result<KernelSigAction, Errno> {
        let index = signo as usize;
        let old = self.actions[index];
        self.log
            .borrow_mut()
            .push(Event::Action(signo, action.copied()));
        if let Some(action) = action {
            self.actions[index] = *action;
        }
        Ok(old)
    }
}

fn ignore_action() -> KernelSigAction {
    KernelSigAction {
        handler: 1,
        mask: [0; 2],
        flags: 0,
        restorer: 0,
    }
}

fn fd_table() -> Vec<FdEntry> {
    vec![FdEntry {
        fd: 1,
        handle: 7,
        kind: 255,
        status: 2,
        event: 0,
        cloexec: false,
    }]
}

#[test]
fn system_inherits_descriptors_and_signal_state() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let original_mask = SigSet::singleton(SIGUSR1);
    let ignored = sigset_bytes(&SigSet::singleton(SIGTERM));
    let original_int = KernelSigAction {
        handler: 0x1234,
        mask: [0; 2],
        flags: 0,
        restorer: 0,
    };
    let original_quit = KernelSigAction {
        handler: 0x5678,
        mask: [0; 2],
        flags: 0,
        restorer: 0,
    };
    let mut process = FakeProcess::new(fd_table(), original_mask, ignored, Rc::clone(&log));
    process.actions[SIGINT as usize] = original_int;
    process.actions[SIGQUIT as usize] = original_quit;
    let backend = FakeBackend::new(Rc::clone(&log));

    let mut shell = ShellSystem::new(&backend, &mut process);
    assert_eq!(
        raven_libc_stdlib::proc::system(&mut shell, Some(b"echo hi")),
        7 << 8
    );

    let request = backend.last_request().expect("spawn request");
    assert_eq!(request.fdmap, vec![FdMapEntry::new(1, 7)]);
    assert_eq!(request.sigmask, sigset_bytes(&original_mask));
    assert_eq!(request.ignored, ignored);
    assert_eq!(process.mask, original_mask);
    assert_eq!(process.actions[SIGINT as usize], original_int);
    assert_eq!(process.actions[SIGQUIT as usize], original_quit);

    let block = signal_set(&[Sig::Chld, Sig::Int, Sig::Quit]);
    let unblock = signal_set(&[Sig::Int, Sig::Quit]);
    assert_eq!(
        *log.borrow(),
        vec![
            Event::Mask(SIG_BLOCK, block),
            Event::Spawn,
            Event::Action(SIGINT, Some(ignore_action())),
            Event::Action(SIGQUIT, Some(ignore_action())),
            Event::Mask(SIG_UNBLOCK, unblock),
            Event::Wait,
            Event::Mask(SIG_SETMASK, original_mask),
            Event::Action(SIGINT, Some(original_int)),
            Event::Action(SIGQUIT, Some(original_quit)),
        ]
    );
}

#[test]
fn system_restores_the_caller_state_when_spawn_fails() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let original_mask = SigSet::singleton(SIGUSR1);
    let mut process = FakeProcess::new(fd_table(), original_mask, [0; 128], Rc::clone(&log));
    let backend = FakeBackend::new(Rc::clone(&log));
    backend.fail_next(raven_libc_proc::errors::ENOSYS);

    let mut shell = ShellSystem::new(&backend, &mut process);
    assert_eq!(
        raven_libc_stdlib::proc::system(&mut shell, Some(b"echo hi")),
        -1
    );

    assert_eq!(process.mask, original_mask);
    let block = signal_set(&[Sig::Chld, Sig::Int, Sig::Quit]);
    assert_eq!(
        *log.borrow(),
        vec![
            Event::Mask(SIG_BLOCK, block),
            Event::Spawn,
            Event::Mask(SIG_SETMASK, original_mask),
        ]
    );
}

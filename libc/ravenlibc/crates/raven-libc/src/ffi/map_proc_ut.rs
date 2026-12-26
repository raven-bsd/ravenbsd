// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::cell::{Cell, RefCell};
use core::ffi::c_int;

use raven_libc_abi::structs::Rusage;
use raven_libc_abi::structs::{PosixSpawnFileActionsT, PosixSpawnattrT, SiginfoT};
use raven_libc_proc::backend::{ProcBackend, WaitResult};
use raven_libc_proc::consts::{P_PID, POSIX_SPAWN_SETPGROUP, WEXITED, WNOHANG};
use raven_libc_proc::errors::{EACCES, ECHILD, ENOENT, ENOSYS};
use raven_libc_proc::ids::SetCred;
use raven_libc_proc::local_backend::LocalBackend;
use raven_libc_proc::request::{ExecRequest, ForkRequest, SpawnRequest};

struct FakeBackend {
    requests: RefCell<alloc::vec::Vec<SpawnRequest>>,
    exec_requests: RefCell<alloc::vec::Vec<ExecRequest>>,
    wait_results: RefCell<alloc::vec::Vec<Result<WaitResult, ProcErrno>>>,
    exec_error: Cell<Option<ProcErrno>>,
}

impl FakeBackend {
    fn new() -> Self {
        Self {
            requests: RefCell::new(alloc::vec::Vec::new()),
            exec_requests: RefCell::new(alloc::vec::Vec::new()),
            wait_results: RefCell::new(alloc::vec::Vec::new()),
            exec_error: Cell::new(None),
        }
    }

    fn fail_next_exec(&self, error: ProcErrno) {
        self.exec_error.set(Some(error));
    }

    fn push_wait_result(&self, result: Result<WaitResult, ProcErrno>) {
        self.wait_results.borrow_mut().push(result);
    }

    fn requests(&self) -> alloc::vec::Vec<SpawnRequest> {
        self.requests.borrow().clone()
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
        self.requests.borrow_mut().push(req.clone());
        Ok(100)
    }

    fn fork(&self, _req: &ForkRequest) -> Result<i32, ProcErrno> {
        Ok(100)
    }

    fn exec(&self, req: &ExecRequest) -> ProcErrno {
        self.exec_requests.borrow_mut().push(req.clone());
        self.exec_error.take().unwrap_or(ENOSYS)
    }

    fn wait(&self, _idtype: u32, _id: i64, _options: u32) -> Result<WaitResult, ProcErrno> {
        let mut results = self.wait_results.borrow_mut();
        if results.is_empty() {
            Err(ECHILD)
        } else {
            results.remove(0)
        }
    }

    fn kill(&self, _pid: i64, _sig: u32, _queue_value: Option<u64>) -> Result<(), ProcErrno> {
        Err(raven_libc_proc::errors::ESRCH)
    }

    fn setpgid(&self, _pid: i32, _pgid: i32) -> Result<(), ProcErrno> {
        Err(ENOSYS)
    }

    fn setsid(&self) -> Result<i32, ProcErrno> {
        Err(ENOSYS)
    }

    fn setcred(&self, _req: &SetCred) -> Result<(), ProcErrno> {
        Err(ENOSYS)
    }

    fn rlimit(
        &self,
        _pid: i32,
        _resource: u32,
        _new: Option<(u64, u64)>,
    ) -> Result<(u64, u64), ProcErrno> {
        Err(ENOSYS)
    }

    fn rusage(&self, _who: i32) -> Result<[u8; 144], ProcErrno> {
        Err(ENOSYS)
    }

    fn prio(&self, _which: u32, _who: i32, _set: Option<i32>) -> Result<i32, ProcErrno> {
        Err(ENOSYS)
    }

    fn sched(
        &self,
        _op: u32,
        _pid: i32,
        _policy: i32,
        _param: [i32; 4],
    ) -> Result<(i32, [i32; 4]), ProcErrno> {
        Err(ENOSYS)
    }

    fn set_title(&self, _title: &[u8]) -> Result<(), ProcErrno> {
        Err(ENOSYS)
    }

    fn prctl(&self, _option: u32, _a: [u64; 4]) -> Result<i64, ProcErrno> {
        Err(ENOSYS)
    }

    fn login(&self, _set: Option<&[u8]>) -> Result<alloc::vec::Vec<u8>, ProcErrno> {
        Err(ENOSYS)
    }

    fn pledge(
        &self,
        _promises: Option<&[u8]>,
        _exec_promises: Option<&[u8]>,
    ) -> Result<(), ProcErrno> {
        Err(ENOSYS)
    }

    fn cap_enter(&self) -> Result<(), ProcErrno> {
        Err(ENOSYS)
    }
}

struct TestEnv;

impl SpawnEnv for TestEnv {
    fn open(&mut self, _path: &[u8], _oflag: i32, _mode: u32) -> Result<u32, ProcErrno> {
        Err(EACCES)
    }

    fn is_dir(&mut self, _handle: u32) -> Result<bool, ProcErrno> {
        Ok(false)
    }

    fn close_temp(&mut self, _handle: u32) {}

    fn fd_path(&mut self, _handle: u32) -> Option<alloc::vec::Vec<u8>> {
        None
    }
}

fn context() -> SpawnCtx<'static> {
    SpawnCtx {
        table: &[],
        cwd: b"/",
        sigmask: [0; 128],
        ignored: [0; 128],
        umask: 0o022,
    }
}

#[test]
fn fork_is_enosys_without_a_kernel_path() {
    let backend = LocalBackend::new(None);
    assert_eq!(fork(&backend), Err(ENOSYS));
}

#[test]
fn fake_backend_forks() {
    let backend = FakeBackend::new();
    assert_eq!(fork(&backend), Ok(100));
}

#[test]
fn exec_reports_the_backend_error() {
    let backend = FakeBackend::new();
    backend.fail_next_exec(ENOENT);
    assert_eq!(
        exec(&backend, b"/", b"/missing", &[], &[], None, (&[], &[])),
        ENOENT
    );
    backend.fail_next_exec(EACCES);
    assert_eq!(
        exec(&backend, b"/", b"/noexec", &[], &[], None, (&[], &[])),
        EACCES
    );
}

#[test]
fn exec_carries_the_resolved_native_handle() {
    let backend = FakeBackend::new();
    backend.fail_next_exec(ENOENT);
    assert_eq!(
        exec(&backend, b"/", b"", &[], &[], Some(0x4000_0001), (&[], &[])),
        ENOENT
    );
    let requests = backend.exec_requests.borrow();
    assert_eq!(requests.last().unwrap().fd_handle, 0x4000_0001);
}

#[test]
fn exec_without_a_descriptor_uses_the_sentinel() {
    let backend = FakeBackend::new();
    backend.fail_next_exec(ENOENT);
    assert_eq!(
        exec(&backend, b"/", b"/image", &[], &[], None, (&[], &[])),
        ENOENT
    );
    let requests = backend.exec_requests.borrow();
    assert_eq!(requests.last().unwrap().fd_handle, u32::MAX);
}

#[test]
fn exec_distinguishes_loader_release_public_close_and_surviving_alias() {
    use raven_abi::exec::{EXEC_FD_RELEASE, EXEC_FD_UNLOCK};
    let backend = FakeBackend::new();
    backend.fail_next_exec(ENOENT);
    assert_eq!(
        exec(
            &backend,
            b"/",
            b"/image",
            &[],
            &[],
            None,
            (&[0x4000_0002, 0x4000_0003], &[0x4000_0003, 0x4000_0004]),
        ),
        ENOENT
    );
    let requests = backend.exec_requests.borrow();
    assert_eq!(
        requests.last().unwrap().close_list,
        vec![
            EXEC_FD_RELEASE | 0x4000_0002,
            EXEC_FD_RELEASE | 0x4000_0003,
            EXEC_FD_UNLOCK | 0x4000_0003,
            EXEC_FD_UNLOCK | 0x4000_0004,
        ]
    );
}

#[test]
fn wait_without_children_is_echild() {
    let backend = LocalBackend::new(None);
    assert_eq!(
        wait(&backend, core::ptr::null_mut(), core::ptr::null_mut()),
        Err(ECHILD)
    );
}

#[test]
fn wait_copies_the_status_and_the_child_usage() {
    let backend = FakeBackend::new();
    let mut rusage = [0u8; 144];
    rusage[0..8].copy_from_slice(&3i64.to_le_bytes());
    rusage[32..40].copy_from_slice(&4096i64.to_le_bytes());
    backend.push_wait_result(Ok(WaitResult {
        pid: 7,
        status: 0x100,
        siginfo: [0; 128],
        rusage,
    }));
    let mut status = 0 as c_int;
    let mut usage = Rusage::ZERO;
    assert_eq!(
        wait_status(&backend, P_ALL, 0, 0, &mut status, &mut usage),
        Ok(7)
    );
    assert_eq!(status, 0x100);
    assert_eq!(usage.ru_utime.tv_sec, 3);
    assert_eq!(usage.ru_maxrss, 4096);
    assert_eq!(usage.__reserved, [0; 16]);
}

/// `waitid` must hand the backend's child event record to the caller, not a zero record.
#[test]
fn waitid_copies_the_child_event() {
    let backend = FakeBackend::new();
    let mut siginfo = [0u8; 128];
    siginfo[0..4].copy_from_slice(&20i32.to_le_bytes());
    siginfo[8..12].copy_from_slice(&1i32.to_le_bytes());
    siginfo[16..20].copy_from_slice(&7i32.to_le_bytes());
    siginfo[24..28].copy_from_slice(&23i32.to_le_bytes());
    backend.push_wait_result(Ok(WaitResult {
        pid: 7,
        status: 0x1700,
        siginfo,
        rusage: [0; 144],
    }));
    let mut info = SiginfoT::ZERO;
    assert_eq!(
        waitid(&backend, P_PID, 7, &mut info, WEXITED as c_int),
        Ok(())
    );
    assert_eq!(info.si_signo, 20);
    assert_eq!(info.si_code, 1);
    assert_eq!(info.__si_fields[0] as u32, 7);
    assert_eq!(info.__si_fields[1] as u32, 23);
}

/// A `WNOHANG` miss must zero the record even if the backend left stale bytes.
#[test]
fn waitid_zeroes_a_wnohang_miss() {
    let backend = FakeBackend::new();
    backend.push_wait_result(Ok(WaitResult {
        pid: 0,
        status: 0,
        siginfo: [0xaa; 128],
        rusage: [0; 144],
    }));
    let mut info = SiginfoT::ZERO;
    assert_eq!(
        waitid(&backend, P_ALL, 0, &mut info, WNOHANG as c_int),
        Ok(())
    );
    assert_eq!(info, SiginfoT::ZERO);
}

#[test]
fn spawn_with_the_fake_backend_returns_a_pid() {
    let backend = FakeBackend::new();
    let mut env = TestEnv;
    let ctx = context();
    assert_eq!(
        spawn(
            &backend,
            &mut env,
            &ctx,
            b"/usr/bin/true",
            false,
            None,
            None,
            None,
            &[],
            &[]
        ),
        Ok(100)
    );
}

#[test]
fn spawn_forwards_pgroup_to_the_native_spawn_request() {
    let backend = FakeBackend::new();
    let mut env = TestEnv;
    let ctx = context();
    let mut attrs = SpawnAttr::new();
    attrs
        .set_flags(POSIX_SPAWN_SETPGROUP)
        .expect("setpgroup flag");
    attrs.set_pgroup(41);
    assert_eq!(
        spawn(
            &backend,
            &mut env,
            &ctx,
            b"/usr/bin/true",
            false,
            None,
            None,
            Some(&attrs),
            &[],
            &[],
        ),
        Ok(100)
    );
    let requests = backend.requests();
    assert_eq!(
        requests[0].spawn_flags & u32::from(POSIX_SPAWN_SETPGROUP as u16),
        u32::from(POSIX_SPAWN_SETPGROUP as u16)
    );
    assert_eq!(requests[0].pgroup, 41);
}

#[test]
fn failing_file_action_spawns_nothing() {
    let backend = FakeBackend::new();
    let mut actions = FileActions::new();
    actions.add_close(1).expect("valid close");
    actions
        .add_open(2, b"/missing", 0, 0)
        .expect("recorded action");
    let mut env = TestEnv;
    let ctx = context();
    assert_eq!(
        spawn(
            &backend,
            &mut env,
            &ctx,
            b"/usr/bin/true",
            false,
            None,
            Some(&actions),
            None,
            &[],
            &[],
        ),
        Err(EACCES)
    );
    assert!(backend.requests().is_empty());
}

#[test]
fn attribute_view_is_the_abi_size() {
    assert_eq!(core::mem::size_of::<SpawnAttrView>(), 336);
    assert_eq!(core::mem::offset_of!(SpawnAttrView, pgroup), 4);
    assert_eq!(core::mem::offset_of!(SpawnAttrView, sigdefault), 8);
    assert_eq!(core::mem::offset_of!(SpawnAttrView, sigmask), 136);
    assert_eq!(core::mem::offset_of!(SpawnAttrView, sched_policy), 264);
    assert_eq!(core::mem::size_of::<PosixSpawnattrT>(), 336);
}

#[test]
fn attribute_round_trip() {
    let mut blob = PosixSpawnattrT::ZERO;
    // SAFETY: the local blob is 336 bytes and writable.
    let view = unsafe { attr_view(&mut blob) };
    let mut model = attr_model(view);
    model.set_flags(0x0a).expect("known flags");
    model.set_pgroup(9);
    model.sched_policy = raven_libc_proc::consts::SCHED_OTHER;
    attr_store(view, &model);
    let back = attr_model(view);
    assert_eq!(back.flags, 0x0a);
    assert_eq!(back.pgroup, 9);
    assert_eq!(back.sched_policy, raven_libc_proc::consts::SCHED_OTHER);
}

#[test]
fn file_actions_lifecycle() {
    assert_eq!(core::mem::size_of::<FileActionsView>(), 80);
    assert_eq!(core::mem::size_of::<PosixSpawnFileActionsT>(), 80);
    let mut blob = PosixSpawnFileActionsT::ZERO;
    // SAFETY: the local blob is 80 bytes and writable.
    let view = unsafe { actions_view(&mut blob) };
    view.init();
    assert!(view.get().is_none());
    view.load().expect("allocates").add_close(1).expect("valid");
    assert_eq!(view.get().expect("present").len(), 1);
    view.destroy();
    assert!(view.get().is_none());
}

#[test]
fn scheduler_table() {
    assert_eq!(
        sched_bounds(raven_libc_proc::consts::SCHED_OTHER),
        Ok((0, 0))
    );
    assert_eq!(
        sched_bounds(raven_libc_proc::consts::SCHED_BATCH),
        Ok((0, 0))
    );
    assert_eq!(
        sched_bounds(raven_libc_proc::consts::SCHED_FIFO),
        Ok((99, 1))
    );
    assert_eq!(sched_bounds(raven_libc_proc::consts::SCHED_RR), Ok((99, 1)));
    assert_eq!(sched_bounds(42), Err(EINVAL));
}

#[test]
fn affinity_reports_online_cpus() {
    let mut set = [0xffu8; 16];
    assert_eq!(fill_affinity(&mut set, 4), Ok(()));
    assert_eq!(&set[..2], &[0x0f, 0x00]);
    assert!(set[2..].iter().all(|byte| *byte == 0));
    let mut tiny = [0u8; 4];
    assert_eq!(fill_affinity(&mut tiny, 4), Err(EINVAL));
}

#[test]
fn affinity_is_bounded_by_the_caller_set() {
    let mut set = [0u8; 8];
    assert_eq!(fill_affinity(&mut set, 64), Ok(()));
    assert!(set.iter().all(|byte| *byte == 0xff));
    let mut one = [0u8; 8];
    assert_eq!(fill_affinity(&mut one, 1), Ok(()));
    assert_eq!(one, [1, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn rlimit_defaults_and_view() {
    let backend = LocalBackend::new(None);
    let pair = rlimit(
        &backend,
        0,
        raven_libc_proc::consts::RLIMIT_NOFILE as c_int,
        core::ptr::null(),
    )
    .expect("default table");
    assert_eq!(pair, (1024, 32768));
    let view = limit(pair);
    assert_eq!(view.rlim_cur, 1024);
    assert_eq!(view.rlim_max, 32768);
}

#[test]
fn times_converts_ticks() {
    assert_eq!(core::mem::size_of::<Tms>(), 32);
    let mut tms = Tms::default();
    assert_eq!(times(&mut tms, 10, 500_000, 100), Ok(1050));
    assert!(tms == Tms::default());
}

#[test]
fn attribute_rejects_unknown_flags() {
    let mut blob = PosixSpawnattrT::ZERO;
    // SAFETY: the local blob is 336 bytes and writable.
    let view = unsafe { attr_view(&mut blob) };
    let mut model = attr_model(view);
    assert_eq!(model.set_flags(0x4000), Err(EINVAL));
}

#[test]
fn groups_go_through_the_backend() {
    let backend = LocalBackend::new(None);
    assert_eq!(getgroups(&backend, 0, core::ptr::null_mut()), Ok(0));
    let mut list = [0u32; 4];
    assert_eq!(getgroups(&backend, 4, list.as_mut_ptr()), Ok(0));
    assert_eq!(setgroups(&backend, 0, core::ptr::null()), Err(ENOSYS));
}

#[test]
fn setlogin_reaches_the_backend_with_the_name() {
    let backend = FakeBackend::new();
    assert_eq!(setlogin(&backend, b"alice"), Err(ENOSYS));
}

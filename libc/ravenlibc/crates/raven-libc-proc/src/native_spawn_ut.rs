// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the P9a native spawner.

use super::*;
use crate::consts::{
    KERNEL_WCONTINUED, P_ALL, P_PID, POSIX_SPAWN_RESETIDS, POSIX_SPAWN_SETPGROUP,
    POSIX_SPAWN_SETSCHEDPARAM, POSIX_SPAWN_SETSCHEDULER, POSIX_SPAWN_SETSID, WCONTINUED, WNOHANG,
};
use crate::errors::{EBADF, ECHILD, EOPNOTSUPP};
use raven_libc_abi::generated::signal::{CLD_EXITED, SIGCHLD};

use core::cell::{Cell, RefCell};

struct FakeLoader {
    load_path: RefCell<String>,
    argv: RefCell<Vec<String>>,
    cwd: RefCell<Vec<u8>>,
    signals: RefCell<SpawnSignals>,
    pgroup: Cell<Option<i32>>,
    handle: u32,
    code: i32,
    close_calls: Cell<usize>,
    waited: Cell<bool>,
    last_options: Cell<u32>,
}

impl FakeLoader {
    fn new(handle: u32, code: i32) -> Self {
        Self {
            load_path: RefCell::new(String::new()),
            argv: RefCell::new(Vec::new()),
            cwd: RefCell::new(Vec::new()),
            signals: RefCell::new(SpawnSignals::default()),
            pgroup: Cell::new(None),
            handle,
            code,
            close_calls: Cell::new(0),
            waited: Cell::new(false),
            last_options: Cell::new(0),
        }
    }
}

impl Loader for FakeLoader {
    #[allow(clippy::too_many_arguments)]
    fn load(
        &self,
        path: &str,
        argv: &[&str],
        _env: &[&str],
        cwd: &[u8],
        _fdmap: &[raven_spawn::SpawnFd],
        signals: &SpawnSignals,
        pgroup: Option<i32>,
    ) -> Result<u32, Errno> {
        *self.load_path.borrow_mut() = path.into();
        *self.cwd.borrow_mut() = cwd.to_vec();
        *self.argv.borrow_mut() = argv.iter().map(|value| (*value).into()).collect();
        *self.signals.borrow_mut() = *signals;
        self.pgroup.set(pgroup);
        self.waited.set(false);
        Ok(self.handle)
    }

    fn wait(&self, _idtype: u32, id: i32, options: u32) -> Result<ChildWait, Errno> {
        self.last_options.set(options);
        if id != 42 && id != 0 {
            return Err(ECHILD);
        }
        if options & WNOHANG != 0 {
            return Ok(ChildWait {
                pid: 0,
                status: 0,
                rusage: [0; 144],
            });
        }
        if self.waited.get() && options & crate::consts::WNOWAIT == 0 {
            return Err(ECHILD);
        }
        if options & crate::consts::WNOWAIT == 0 {
            self.waited.set(true);
        }
        let mut rusage = [0u8; 144];
        rusage[0] = 1;
        Ok(ChildWait {
            pid: 42,
            status: self.code << 8,
            rusage,
        })
    }

    fn close(&self, _handle: u32) -> Result<(), Errno> {
        self.close_calls.set(self.close_calls.get() + 1);
        Ok(())
    }
}

struct FakeInfo {
    pid: i32,
    fail: bool,
}

impl HandleInfo for FakeInfo {
    fn pid_for_handle(&self, _handle: u32) -> Result<i32, Errno> {
        if self.fail { Err(EBADF) } else { Ok(self.pid) }
    }
}

fn request(path: &[u8], cwd: &[u8], argv: &[&[u8]]) -> SpawnRequest {
    SpawnRequest {
        spawn_flags: 0,
        pgroup: 0,
        sigdefault: [0; 128],
        sigmask: [0; 128],
        ignored: [0; 128],
        sched_policy: 0,
        sched_prio: 0,
        umask: 0,
        tcpgrp_fd: -1,
        path: path.to_vec(),
        cwd: cwd.to_vec(),
        argv: argv.iter().map(|value| value.to_vec()).collect(),
        envp: Vec::new(),
        fdmap: Vec::new(),
    }
}

#[test]
fn spawn_resolves_a_relative_path_and_records_the_pid() {
    let loader = FakeLoader::new(7, 0);
    let spawner = NativeSpawner::new(
        loader,
        FakeInfo {
            pid: 42,
            fail: false,
        },
    );
    let pid = spawner
        .spawn(&request(
            b"ls",
            b"/bin",
            &[b"/bin/ls".as_slice(), b"-l".as_slice()],
        ))
        .expect("spawn");
    assert_eq!(pid, 42);
    assert_eq!(*spawner.loader.load_path.borrow(), "/bin/ls");
    assert_eq!(*spawner.loader.cwd.borrow(), b"/bin");
    assert_eq!(
        *spawner.loader.argv.borrow(),
        vec!["/bin/ls".to_string(), "-l".to_string()]
    );
}

#[test]
fn invalid_cwd_is_rejected_before_the_loader() {
    let spawner = NativeSpawner::new(
        FakeLoader::new(7, 0),
        FakeInfo {
            pid: 1,
            fail: false,
        },
    );
    assert_eq!(
        spawner.spawn(&request(b"ls", b"bin", &[])).unwrap_err(),
        EINVAL
    );
    assert_eq!(
        spawner.spawn(&request(b"ls", b"", &[])).unwrap_err(),
        EINVAL
    );
    let long = vec![b'/'; 4096];
    assert_eq!(
        spawner.spawn(&request(b"ls", &long, &[])).unwrap_err(),
        ENAMETOOLONG
    );
}

#[test]
fn spawn_keeps_an_absolute_path_and_a_scheme_path() {
    let loader = FakeLoader::new(7, 0);
    let spawner = NativeSpawner::new(
        loader,
        FakeInfo {
            pid: 1,
            fail: false,
        },
    );
    spawner
        .spawn(&request(b"/bin/ls", b"/tmp", &[]))
        .expect("absolute spawn");
    assert_eq!(*spawner.loader.load_path.borrow(), "/bin/ls");
    spawner
        .spawn(&request(b"file:/root/bin/ls", b"/tmp", &[]))
        .expect("scheme spawn");
    assert_eq!(*spawner.loader.load_path.borrow(), "file:/root/bin/ls");
}

#[test]
fn spawn_closes_the_handle_when_pid_conversion_fails() {
    let loader = FakeLoader::new(7, 0);
    let spawner = NativeSpawner::new(loader, FakeInfo { pid: 0, fail: true });
    assert_eq!(spawner.spawn(&request(b"/bin/ls", b"/", &[])), Err(EBADF));
    assert_eq!(spawner.loader.close_calls.get(), 1);
}

#[test]
fn non_utf8_arguments_are_rejected_before_the_loader() {
    let loader = FakeLoader::new(7, 0);
    let spawner = NativeSpawner::new(
        loader,
        FakeInfo {
            pid: 1,
            fail: false,
        },
    );
    assert_eq!(
        spawner.spawn(&request(b"/bin/ls", b"/", &[b"\xff".as_slice()])),
        Err(EINVAL)
    );
    assert_eq!(*spawner.loader.load_path.borrow(), "");
}

#[test]
fn wait_encodes_the_exit_status_and_closes_the_handle() {
    let loader = FakeLoader::new(7, 42);
    let spawner = NativeSpawner::new(
        loader,
        FakeInfo {
            pid: 42,
            fail: false,
        },
    );
    spawner
        .spawn(&request(b"/bin/ls", b"/", &[]))
        .expect("spawn");
    let result = spawner.wait(P_PID, 42, 0).expect("wait");
    assert_eq!(result.pid, 42);
    assert_eq!(result.status, 42 << 8);
    assert_eq!(spawner.loader.close_calls.get(), 1);
    assert_eq!(spawner.wait(P_PID, 42, 0), Err(ECHILD));
}

/// Read one little-endian `i32` from a `siginfo_t` byte record.
fn siginfo_word(info: &[u8; 128], offset: usize) -> i32 {
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(&info[offset..offset + 4]);
    i32::from_le_bytes(bytes)
}

/// `waitid` must report the child event, not a zero record: `si_signo`, `si_code`, `si_pid`
/// and `si_status` come from the completed wait, `WNOWAIT` leaves the event reapable, and
/// `wait4`-style usage is not discarded.
#[test]
fn waitid_reports_the_real_child_event() {
    let loader = FakeLoader::new(7, 42);
    let spawner = NativeSpawner::new(
        loader,
        FakeInfo {
            pid: 42,
            fail: false,
        },
    );
    spawner
        .spawn(&request(b"/bin/ls", b"/", &[]))
        .expect("spawn");

    let miss = spawner.wait(P_ALL, 0, WNOHANG).expect("wnohang");
    assert_eq!(miss.pid, 0);
    assert!(miss.siginfo.iter().all(|byte| *byte == 0));

    let event = spawner
        .wait(P_PID, 42, crate::consts::WNOWAIT)
        .expect("waitid");
    assert_eq!(event.pid, 42);
    assert_eq!(siginfo_word(&event.siginfo, 0), SIGCHLD);
    assert_eq!(siginfo_word(&event.siginfo, 8), CLD_EXITED);
    assert_eq!(siginfo_word(&event.siginfo, 16), 42);
    assert_eq!(siginfo_word(&event.siginfo, 24), 42);
    assert!(
        event.rusage.iter().any(|byte| *byte != 0),
        "wait4 usage must carry the completed child accounting"
    );

    let reaped = spawner.wait(P_PID, 42, 0).expect("reap");
    assert_eq!(reaped.pid, 42);
    assert_eq!(spawner.wait(P_PID, 42, 0), Err(ECHILD));
}

#[test]
fn wait_releases_the_table_slot() {
    let loader = FakeLoader::new(7, 0);
    let spawner = NativeSpawner::new(
        loader,
        FakeInfo {
            pid: 42,
            fail: false,
        },
    );
    for _ in 0..MAX_CHILDREN * 2 {
        spawner
            .spawn(&request(b"/bin/ls", b"/", &[]))
            .expect("spawn");
        spawner.wait(P_PID, 42, 0).expect("wait");
    }
}

#[test]
fn wait_for_an_unknown_child_is_echild() {
    let loader = FakeLoader::new(7, 0);
    let spawner = NativeSpawner::new(
        loader,
        FakeInfo {
            pid: 1,
            fail: false,
        },
    );
    assert_eq!(spawner.wait(P_PID, 99, 0), Err(ECHILD));
}

#[test]
fn wnohang_does_not_reap_and_wait_any_uses_the_kernel_seam() {
    let loader = FakeLoader::new(7, 0);
    let spawner = NativeSpawner::new(
        loader,
        FakeInfo {
            pid: 42,
            fail: false,
        },
    );
    spawner
        .spawn(&request(b"/bin/ls", b"/", &[]))
        .expect("spawn");
    let miss = spawner.wait(P_PID, 42, WNOHANG).expect("wnohang");
    assert_eq!(miss.pid, 0);
    assert_eq!(spawner.loader.close_calls.get(), 0);
    let ready = spawner.wait(P_ALL, 0, 0).expect("wait any");
    assert_eq!(ready.pid, 42);
    assert_eq!(spawner.loader.close_calls.get(), 1);
}

#[test]
fn wait_translates_public_continued_to_the_kernel_word() {
    let loader = FakeLoader::new(7, 0);
    let spawner = NativeSpawner::new(
        loader,
        FakeInfo {
            pid: 42,
            fail: false,
        },
    );
    spawner
        .spawn(&request(b"/bin/ls", b"/", &[]))
        .expect("spawn");
    spawner.wait(P_PID, 42, WCONTINUED).expect("wait");
    assert_eq!(spawner.loader.last_options.get(), KERNEL_WCONTINUED);
}

#[test]
fn unsupported_spawn_attributes_are_rejected_explicitly() {
    let loader = FakeLoader::new(7, 0);
    let spawner = NativeSpawner::new(
        loader,
        FakeInfo {
            pid: 1,
            fail: false,
        },
    );
    for flag in [
        POSIX_SPAWN_SETSID,
        POSIX_SPAWN_SETSCHEDULER,
        POSIX_SPAWN_SETSCHEDPARAM,
    ] {
        let mut spawn = request(b"/bin/ls", b"/", &[]);
        spawn.spawn_flags = u32::from(flag as u16);
        assert_eq!(spawner.spawn(&spawn), Err(EOPNOTSUPP));
    }
    assert_eq!(*spawner.loader.load_path.borrow(), "");
}

#[test]
fn spawn_setpgroup_and_resetids_take_effect() {
    let loader = FakeLoader::new(7, 0);
    let spawner = NativeSpawner::new(
        loader,
        FakeInfo {
            pid: 42,
            fail: false,
        },
    );
    let mut spawn = request(b"/bin/ls", b"/", &[]);
    spawn.spawn_flags = u32::from((POSIX_SPAWN_SETPGROUP | POSIX_SPAWN_RESETIDS) as u16);
    spawn.pgroup = 0;
    assert_eq!(
        spawner.spawn(&spawn),
        Ok(42),
        "valid process-group and reset-id attributes must take effect"
    );
    assert_eq!(spawner.loader.pgroup.get(), Some(0));
    assert_eq!(*spawner.loader.load_path.borrow(), "/bin/ls");

    let mut invalid = request(b"/bin/ls", b"/", &[]);
    invalid.spawn_flags = u32::from(POSIX_SPAWN_SETPGROUP as u16);
    invalid.pgroup = -1;
    assert_eq!(spawner.spawn(&invalid), Err(EINVAL));
    assert_eq!(*spawner.loader.load_path.borrow(), "/bin/ls");

    let mut explicit = request(b"/bin/ls", b"/", &[]);
    explicit.spawn_flags = u32::from(POSIX_SPAWN_SETPGROUP as u16);
    explicit.pgroup = 77;
    assert_eq!(spawner.spawn(&explicit), Ok(42));
    assert_eq!(spawner.loader.pgroup.get(), Some(77));
}

#[test]
fn signal_attributes_are_forwarded_to_the_loader() {
    let loader = FakeLoader::new(7, 0);
    let spawner = NativeSpawner::new(
        loader,
        FakeInfo {
            pid: 1,
            fail: false,
        },
    );
    let mut spawn = request(b"/bin/ls", b"/", &[]);
    spawn.sigmask = [1; 128];
    spawn.sigdefault = [2; 128];
    spawn.ignored = [3; 128];
    spawner.spawn(&spawn).expect("spawn");
    assert_eq!(
        *spawner.loader.signals.borrow(),
        SpawnSignals {
            sigmask: [1; 128],
            sigdefault: [2; 128],
            ignored: [3; 128],
        }
    );
}

#[test]
fn an_empty_signal_request_builds_no_attribute_page() {
    assert!(SignalPage::build(&SpawnSignals::default()).is_none());
}

#[test]
fn the_attribute_page_carries_all_three_signal_sets() {
    let signals = SpawnSignals {
        sigmask: [1; 128],
        sigdefault: [2; 128],
        ignored: [3; 128],
    };
    let page = SignalPage::build(&signals).expect("page");
    assert_eq!(page.bytes.len(), 384);
    assert_eq!(page.bytes.get(..128), Some(&signals.sigmask[..]));
    assert_eq!(page.bytes.get(128..256), Some(&signals.sigdefault[..]));
    assert_eq!(page.bytes.get(256..384), Some(&signals.ignored[..]));
    assert_eq!(
        page.auxv(0x1000),
        alloc::vec![
            (AT_RAVEN_SIGMASK, 0x1000),
            (AT_RAVEN_SIGDEFAULT, 0x1080),
            (AT_RAVEN_SIGIGNORE, 0x1100),
            (AT_RAVEN_ABI, raven_abi::ABI_VERSION as usize),
        ]
    );
}

#[test]
fn the_stack_augmentation_keeps_strings_and_moves_the_auxv() {
    let word = core::mem::size_of::<usize>();
    // argc=1, argv[0]=0xAA, NULL, env NULL, auxv (AT_PAGESZ,7), (AT_NULL,0).
    let mut image = Vec::new();
    image.extend_from_slice(&1usize.to_le_bytes());
    image.extend_from_slice(&0xAAusize.to_le_bytes());
    image.extend_from_slice(&0usize.to_le_bytes());
    image.extend_from_slice(&0usize.to_le_bytes());
    image.extend_from_slice(&6usize.to_le_bytes());
    image.extend_from_slice(&7usize.to_le_bytes());
    image.extend_from_slice(&[0u8; 16]);
    let (rewritten, shift) = augment_stack(&image, &[(AT_RAVEN_SIGMASK, 0x1000)]).expect("stack");
    assert_eq!(shift, word * 2);
    assert_eq!(rewritten.len(), image.len() + shift);
    // The original prefix through the last real auxv pair is unchanged.
    assert_eq!(
        rewritten.get(..image.len() - 16),
        image.get(..image.len() - 16)
    );
    let pair_at = image.len() - 16;
    assert_eq!(read_word(&rewritten, pair_at), Some(AT_RAVEN_SIGMASK));
    assert_eq!(read_word(&rewritten, pair_at + word), Some(0x1000));
}

#[test]
fn command_name_uses_argv_zero() {
    assert_eq!(command_name(&["ls", "-l"], "/bin/ls"), "ls");
}

#[test]
fn command_name_falls_back_to_the_image_path() {
    assert_eq!(command_name(&[], "/bin/ls"), "/bin/ls");
    assert_eq!(command_name(&[""], "/bin/ls"), "/bin/ls");
}

#[test]
fn command_name_is_bounded_at_a_utf8_boundary() {
    let long = "é".repeat(MAX_COMMAND);
    let name = command_name(&[long.as_str()], "/bin/ls");
    assert!(name.len() <= MAX_COMMAND);
    assert!(name.is_char_boundary(name.len()));
}

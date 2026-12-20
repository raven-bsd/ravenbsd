// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `poll` tests.

use alloc::vec;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_libc_abi::fcntl;
use raven_libc_abi::poll::{POLLHUP, POLLIN, POLLNVAL, POLLOUT};
use raven_libc_abi::structs::Pollfd;

use crate::backend::{FakeSys, SysBackend};
use crate::fd::OfdKind;
use crate::platform::Platform;
use crate::poll::{
    EV_HUP, EV_READABLE, EV_SIGNALED, EV_WRITABLE, MAX_POLL_FDS, poll, ppoll, validate_user_range,
};

#[cfg(target_arch = "aarch64")]
use raven_abi::layout::aarch64::{USER_END, USER_MIN};
#[cfg(target_arch = "x86_64")]
use raven_abi::layout::x86_64::{USER_END, USER_MIN};

fn regular_file_platform() -> Platform<FakeSys> {
    let fake = FakeSys::new();
    fake.file(b"/a", b"x");
    Platform::new(fake)
}

#[test]
fn zero_fds_waits_for_the_timeout() {
    let platform = regular_file_platform();
    let before = platform.backend().now_ns();
    let mut fds: [Pollfd; 0] = [];
    assert_eq!(poll(&platform, &mut fds, 1000), Ok(0));
    assert_eq!(
        platform.backend().now_ns().saturating_sub(before),
        1_000_000_000,
        "an empty poll set must sleep for the requested timeout"
    );
}

#[test]
fn regular_file_is_immediately_readable() {
    let platform = regular_file_platform();
    let fd = platform
        .open(b"/a", fcntl::O_RDONLY as u32, 0)
        .expect("open");
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 1000), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLIN);
}

#[test]
fn regular_file_is_immediately_writable() {
    let platform = regular_file_platform();
    let fd = platform.open(b"/a", fcntl::O_RDWR as u32, 0).expect("open");
    let mut fds = [Pollfd {
        fd,
        events: POLLOUT as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 1000), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLOUT);
}

#[test]
fn invalid_fd_is_pollnval() {
    let platform = regular_file_platform();
    let mut fds = [Pollfd {
        fd: 99,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 0), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLNVAL);
}

#[test]
fn a_ready_regular_file_does_not_hide_a_ready_pipe() {
    // FreeBSD pollscan sets revents for every descriptor before it decides whether to wait
    // (sys/kern/sys_generic.c::pollscan); a regular file that is always ready must not make
    // poll stop before it examines the other descriptors in the same call.
    let platform = regular_file_platform();
    let file = platform
        .open(b"/a", fcntl::O_RDONLY as u32, 0)
        .expect("open");
    let pipe = platform
        .install(
            Handle(7),
            OfdKind::Pipe,
            fcntl::O_RDONLY as u32,
            None,
            false,
        )
        .expect("install");
    platform.backend().ready(Handle(7), EV_READABLE);
    let mut fds = [
        Pollfd {
            fd: file,
            events: POLLIN as i16,
            revents: 0,
        },
        Pollfd {
            fd: pipe,
            events: POLLIN as i16,
            revents: 0,
        },
    ];
    assert_eq!(poll(&platform, &mut fds, 1000), Ok(2));
    assert_eq!(fds[0].revents as i32, POLLIN);
    assert_eq!(fds[1].revents as i32, POLLIN);
}

#[test]
fn a_ready_file_does_not_wait_indefinitely_for_an_empty_pipe() {
    let platform = regular_file_platform();
    let file = platform.open(b"/a", fcntl::O_RDONLY as u32, 0).unwrap();
    let pipe = platform
        .install(
            Handle(7),
            OfdKind::Pipe,
            fcntl::O_RDONLY as u32,
            None,
            false,
        )
        .unwrap();
    let mut fds = [
        Pollfd {
            fd: file,
            events: POLLIN as i16,
            revents: 0,
        },
        Pollfd {
            fd: pipe,
            events: POLLIN as i16,
            revents: 0,
        },
    ];
    let before = platform.backend().now_ns();
    assert_eq!(poll(&platform, &mut fds, -1), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLIN);
    assert_eq!(fds[1].revents, 0);
    assert_eq!(
        platform.backend().now_ns() - before,
        1,
        "the kernel needs a finite one-nanosecond wait for a readiness scan"
    );
}

#[test]
fn an_invalid_entry_does_not_hide_a_ready_pipe() {
    // pollscan marks an unknown fd POLLNVAL and continues the same scan; the other ready
    // descriptors are still part of the result.
    let platform = regular_file_platform();
    let pipe = platform
        .install(
            Handle(7),
            OfdKind::Pipe,
            fcntl::O_RDONLY as u32,
            None,
            false,
        )
        .expect("install");
    platform.backend().ready(Handle(7), EV_READABLE);
    let mut fds = [
        Pollfd {
            fd: 99,
            events: POLLIN as i16,
            revents: 0,
        },
        Pollfd {
            fd: pipe,
            events: POLLIN as i16,
            revents: 0,
        },
    ];
    assert_eq!(poll(&platform, &mut fds, 1000), Ok(2));
    assert_eq!(fds[0].revents as i32, POLLNVAL);
    assert_eq!(fds[1].revents as i32, POLLIN);
}

#[test]
fn a_hangup_never_reports_pollout() {
    // FreeBSD pollscan drops POLLOUT from a revents word that carries POLLHUP; POSIX requires
    // that the two never appear together.
    let platform = regular_file_platform();
    let pipe = platform
        .install(
            Handle(7),
            OfdKind::Pipe,
            fcntl::O_WRONLY as u32,
            None,
            false,
        )
        .expect("install");
    platform.backend().ready(Handle(7), EV_WRITABLE | EV_HUP);
    let mut fds = [Pollfd {
        fd: pipe,
        events: POLLOUT as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 1000), Ok(1));
    assert_eq!(
        fds[0].revents as i32, POLLHUP,
        "a hung-up descriptor must not also be reported writable"
    );
}

#[test]
fn negative_fd_is_ignored() {
    let platform = regular_file_platform();
    let mut fds = [Pollfd {
        fd: -1,
        events: POLLIN as i16,
        revents: 0x7f,
    }];
    assert_eq!(poll(&platform, &mut fds, 0), Ok(0));
    assert_eq!(fds[0].revents, 0);
}

#[test]
fn tty_hup_is_reported() {
    let fake = FakeSys::new();
    fake.tty(b"/dev/tty");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/dev/tty", fcntl::O_RDWR as u32, 0)
        .expect("open");
    let handle = platform.get(fd).expect("ref").handle();
    platform.backend().ready(handle, 4);
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 100), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLHUP);
}

/// A `Tty` marked as the pty master; `path` is `None` for `posix_openpt` and `/dev/ptmx` for
/// the clone-device SchemeFile.
fn master_tty_platform(path: Option<&[u8]>) -> (Platform<FakeSys>, i32) {
    let fake = FakeSys::new();
    fake.tty(b"/dev/tty");
    let flags = u32::from(raven_proto_fs::WIRE_OPEN_READ | raven_proto_fs::WIRE_OPEN_WRITE);
    let handle = fake.open(b"file:/dev/tty", flags).expect("open");
    fake.ready(handle, 1);
    let platform = Platform::new(fake);
    let path = path.map(|value| alloc::vec::Vec::from(value).into_boxed_slice());
    let fd = platform
        .install(handle, OfdKind::Tty, fcntl::O_RDWR as u32, path, false)
        .expect("install");
    platform.get(fd).expect("ref").set_pty_master();
    (platform, fd)
}

#[test]
fn a_pty_master_eof_read_makes_the_next_poll_report_hup() {
    let (platform, fd) = master_tty_platform(None);
    let mut byte = [0u8; 1];
    assert_eq!(platform.read(fd, &mut byte), Ok(0), "fake tty read is EOF");
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 100), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLIN | POLLHUP);
}

#[test]
fn a_scheme_clone_master_eof_read_makes_the_next_poll_report_hup() {
    let (platform, fd) = master_tty_platform(Some(b"/dev/ptmx"));
    let mut byte = [0u8; 1];
    assert_eq!(platform.read(fd, &mut byte), Ok(0), "fake tty read is EOF");
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 100), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLIN | POLLHUP);
}

#[test]
fn a_zero_length_master_read_is_not_a_hangup() {
    let (platform, fd) = master_tty_platform(None);
    assert_eq!(platform.read(fd, &mut []), Ok(0));
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 100), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLIN, "an empty read is not EOF");
}

#[test]
fn a_named_tty_read_eof_is_not_a_master_hangup() {
    let (platform, fd) = tty_platform();
    let handle = platform.get(fd).expect("ref").handle();
    platform.backend().ready(handle, 1);
    let mut byte = [0u8; 1];
    assert_eq!(platform.read(fd, &mut byte), Ok(0), "fake tty read is EOF");
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 100), Ok(1));
    assert_eq!(
        fds[0].revents as i32, POLLIN,
        "a slave/console is not a hung-up master"
    );
}

#[test]
fn tty_timeout_returns_zero() {
    let fake = FakeSys::new();
    fake.tty(b"/dev/tty");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/dev/tty", fcntl::O_RDWR as u32, 0)
        .expect("open");
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 1), Ok(0));
    assert_eq!(fds[0].revents, 0);
}

#[test]
fn too_many_fds_is_einval() {
    let platform = regular_file_platform();
    let mut fds = vec![
        Pollfd {
            fd: -1,
            events: 0,
            revents: 0
        };
        MAX_POLL_FDS + 1
    ];
    assert_eq!(poll(&platform, &mut fds, 0), Err(Errno::EINVAL));
}

#[test]
fn a_timeout_below_minus_one_is_einval() {
    // FreeBSD libc turns the millisecond timeout into a timespec; `-2` becomes a negative
    // tv_nsec and `kern_poll_kfds` rejects it with EINVAL. Only `-1` means "no timeout".
    let platform = regular_file_platform();
    let mut fds: [Pollfd; 0] = [];
    assert_eq!(poll(&platform, &mut fds, -2), Err(Errno::EINVAL));
}

#[test]
fn ppoll_reports_the_poll_result() {
    let platform = regular_file_platform();
    let mut fds = [Pollfd {
        fd: 0,
        events: POLLIN as i16,
        revents: 0,
    }];
    let timeout = raven_libc_abi::structs::Timespec {
        tv_sec: 0,
        tv_nsec: 1_000_000,
    };
    assert_eq!(ppoll(&platform, &mut fds, Some(&timeout), None), Ok(1));
    assert_eq!(fds[0].revents, POLLNVAL as i16);
}

/// The fake clock advances by the wait duration, so `now_ns` is the converted timeout.
fn ppoll_wait_ns(timeout: Option<&raven_libc_abi::structs::Timespec>) -> u64 {
    let (platform, fd) = tty_platform();
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(ppoll(&platform, &mut fds, timeout, None), Ok(0));
    platform.backend().now_ns()
}

#[test]
fn ppoll_null_timeout_does_not_convert_to_an_error() {
    // A null timespec is an infinite wait; a ready descriptor proves the call accepts it without
    // touching the deadline. An idle descriptor would block forever by contract.
    let platform = regular_file_platform();
    let mut fds = [Pollfd {
        fd: 0,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(ppoll(&platform, &mut fds, None, None), Ok(1));
    assert_eq!(fds[0].revents, POLLNVAL as i16);
    assert_eq!(platform.backend().now_ns(), 0);
}

#[test]
fn ppoll_zero_timeout_is_a_nonblocking_probe() {
    let timeout = raven_libc_abi::structs::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(ppoll_wait_ns(Some(&timeout)), 1);
}

#[test]
fn ppoll_sub_millisecond_timeout_rounds_up() {
    let timeout = raven_libc_abi::structs::Timespec {
        tv_sec: 0,
        tv_nsec: 1,
    };
    assert_eq!(ppoll_wait_ns(Some(&timeout)), 1_000_000);
}

#[test]
fn ppoll_whole_seconds_convert_to_milliseconds() {
    let timeout = raven_libc_abi::structs::Timespec {
        tv_sec: 2,
        tv_nsec: 0,
    };
    assert_eq!(ppoll_wait_ns(Some(&timeout)), 2_000_000_000);
}

#[test]
fn ppoll_rejects_a_negative_seconds_timeout() {
    let (platform, fd) = tty_platform();
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    let timeout = raven_libc_abi::structs::Timespec {
        tv_sec: -1,
        tv_nsec: 0,
    };
    assert_eq!(
        ppoll(&platform, &mut fds, Some(&timeout), None),
        Err(Errno::EINVAL)
    );
}

#[test]
fn ppoll_rejects_a_nanosecond_field_at_one_second() {
    let (platform, fd) = tty_platform();
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    let timeout = raven_libc_abi::structs::Timespec {
        tv_sec: 0,
        tv_nsec: 1_000_000_000,
    };
    assert_eq!(
        ppoll(&platform, &mut fds, Some(&timeout), None),
        Err(Errno::EINVAL)
    );
}

fn tty_platform() -> (Platform<FakeSys>, i32) {
    let fake = FakeSys::new();
    fake.tty(b"/dev/tty");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/dev/tty", fcntl::O_RDWR as u32, 0)
        .expect("open");
    (platform, fd)
}

#[test]
fn two_entries_for_one_descriptor_register_it_once() {
    let (platform, fd) = tty_platform();
    let handle = platform.get(fd).expect("ref").handle();
    platform.backend().ready(handle, 1);
    let mut fds = [
        Pollfd {
            fd,
            events: POLLIN as i16,
            revents: 0,
        },
        Pollfd {
            fd,
            events: POLLOUT as i16,
            revents: 0,
        },
    ];
    assert_eq!(poll(&platform, &mut fds, 100), Ok(1), "not EEXIST");
    assert_eq!(fds[0].revents as i32, POLLIN);
    assert_eq!(fds[1].revents, 0, "the writer entry did not ask for POLLIN");
}

#[test]
fn every_entry_for_a_shared_descriptor_gets_its_own_revents() {
    let (platform, fd) = tty_platform();
    let handle = platform.get(fd).expect("ref").handle();
    platform.backend().ready(handle, 3);
    let mut fds = [
        Pollfd {
            fd,
            events: POLLIN as i16,
            revents: 0,
        },
        Pollfd {
            fd,
            events: POLLOUT as i16,
            revents: 0,
        },
        Pollfd {
            fd,
            events: (POLLIN | POLLOUT) as i16,
            revents: 0,
        },
    ];
    assert_eq!(poll(&platform, &mut fds, 100), Ok(3));
    assert_eq!(fds[0].revents as i32, POLLIN);
    assert_eq!(fds[1].revents as i32, POLLOUT);
    assert_eq!(fds[2].revents as i32, POLLIN | POLLOUT);
}

#[test]
fn a_failed_poll_leaves_the_cached_queue_usable() {
    let (platform, fd) = tty_platform();
    let handle = platform.get(fd).expect("ref").handle();
    for _ in 0..3 {
        platform.backend().ready(handle, 1);
        let mut fds = [
            Pollfd {
                fd,
                events: POLLIN as i16,
                revents: 0,
            },
            Pollfd {
                fd,
                events: POLLOUT as i16,
                revents: 0,
            },
        ];
        assert_eq!(poll(&platform, &mut fds, 100), Ok(1));
    }
}

#[test]
fn an_entry_with_no_events_is_not_ready() {
    let (platform, fd) = tty_platform();
    let mut fds = [
        Pollfd {
            fd,
            events: POLLIN as i16,
            revents: 0,
        },
        Pollfd {
            fd,
            events: 0,
            revents: 0,
        },
    ];
    assert_eq!(poll(&platform, &mut fds, 1), Ok(0));
    assert_eq!(fds[1].revents, 0);
}

#[test]
fn poll_recovers_from_a_foreign_waiting_event_queue() {
    let platform = Platform::new(FakeSys::new());
    let fd = platform
        .install(Handle(7), OfdKind::Socket, 2, None, false)
        .expect("install");
    let ofd = platform.get(fd).expect("fd").index();
    platform.set_ofd_event(ofd, Handle(9)).expect("event");
    platform.backend().ready(Handle(9), EV_SIGNALED);
    platform
        .backend()
        .fail_next(crate::backend::Fault::EvqWait, Errno::EBUSY);
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 100), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLIN);
}

#[test]
fn a_stored_readiness_mask_is_not_a_poll_verdict() {
    let platform = Platform::new(FakeSys::new());
    let fd = platform
        .install(Handle(7), OfdKind::Socket, 2, None, false)
        .expect("install");
    let ofd = platform.get(fd).expect("fd").index();
    platform.set_ofd_event(ofd, Handle(9)).expect("event");
    // A previous event/replay is only a wake hint. With nothing currently ready, poll must
    // time out instead of reporting the stored mask as POLLIN.
    platform.get(fd).expect("fd").set_poll_rearm(EV_SIGNALED);
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 1), Ok(0));
    assert_eq!(fds[0].revents, 0);
}

#[test]
fn zero_timeout_reports_current_readiness() {
    let fake = FakeSys::new();
    fake.tty(b"/dev/tty");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/dev/tty", fcntl::O_RDWR as u32, 0)
        .expect("open");
    let handle = platform.get(fd).expect("ref").handle();
    platform.backend().ready(handle, 1);
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 0), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLIN);
}

#[test]
fn eventfd_signaled_level_is_readable() {
    let platform = Platform::new(FakeSys::new());
    let fd = platform
        .install(Handle(7), OfdKind::EventFd, 2, None, false)
        .expect("install");
    let ofd = platform.get(fd).expect("fd").index();
    platform.set_ofd_event(ofd, Handle(9)).expect("event");
    platform.backend().ready(Handle(9), EV_SIGNALED);
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 0), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLIN);
}

#[test]
fn timerfd_signaled_level_is_readable() {
    let platform = Platform::new(FakeSys::new());
    let fd = platform
        .install(Handle(7), OfdKind::Timer, 2, None, false)
        .expect("install");
    let ofd = platform.get(fd).expect("fd").index();
    platform.set_ofd_event(ofd, Handle(9)).expect("event");
    platform.backend().ready(Handle(9), EV_SIGNALED);
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 100), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLIN);
}

#[test]
fn user_range_accepts_a_window_inside_the_user_space() {
    assert_eq!(validate_user_range(USER_MIN, 8), Ok(()));
    assert_eq!(validate_user_range(USER_END - 8, 8), Ok(()));
}

#[test]
fn user_range_rejects_the_donor_minus_one_pointer() {
    assert_eq!(validate_user_range(u64::MAX, 8), Err(Errno::EFAULT));
}

#[test]
fn user_range_rejects_a_null_pointer() {
    assert_eq!(validate_user_range(0, 8), Err(Errno::EFAULT));
}

#[test]
fn user_range_rejects_a_kernel_half_pointer() {
    assert_eq!(
        validate_user_range(0xFFFF_8000_0000_0000, 8),
        Err(Errno::EFAULT)
    );
}

#[test]
fn user_range_rejects_a_length_past_the_user_end() {
    assert_eq!(validate_user_range(USER_END - 1, 2), Err(Errno::EFAULT));
}

#[test]
fn user_range_rejects_an_address_that_overflows() {
    assert_eq!(validate_user_range(USER_END, u64::MAX), Err(Errno::EFAULT));
}

#[test]
fn user_range_allows_an_empty_range_at_the_end() {
    assert_eq!(validate_user_range(USER_END, 0), Ok(()));
}

/// A tty whose `GET_READY` answers `bits`.
fn tty_ready_platform(bits: u32) -> (Platform<FakeSys>, i32) {
    let fake = FakeSys::new();
    fake.tty(b"/dev/tty");
    let flags = u32::from(raven_proto_fs::WIRE_OPEN_READ | raven_proto_fs::WIRE_OPEN_WRITE);
    let handle = fake.open(b"file:/dev/tty", flags).expect("open");
    fake.tty_ready(handle, bits);
    let platform = Platform::new(fake);
    let fd = platform
        .install(handle, OfdKind::Tty, fcntl::O_RDWR as u32, None, false)
        .expect("install");
    (platform, fd)
}

#[test]
fn subscribed_pty_and_idle_socket_share_one_wait() {
    let (platform, fd) = tty_ready_platform(raven_proto_tty::READY_WRITABLE);
    let backend = platform.backend();
    backend.tty_event(platform.get(fd).unwrap().handle(), None);
    let socket = platform
        .install(Handle(77), OfdKind::Socket, 2, None, false)
        .unwrap();
    let index = platform.get(socket).unwrap().index();
    platform.set_ofd_event(index, Handle(78)).unwrap();
    let mut fds = pollin_entries(&[fd, socket, fd]);
    let before = backend.open_handles();
    assert_eq!(poll(&platform, &mut fds, 250), Ok(0));
    let waits = backend
        .trace()
        .iter()
        .filter(|&&op| op == 0x4556_5157)
        .count();
    assert_eq!(waits, 1, "an idle PTY must not force 1 ms socket scans");
    assert_eq!(backend.open_handles(), before);
    assert_eq!(backend.handle_close_calls(), 1);
    assert!(backend.sleeps().is_empty());
}

#[test]
fn subscribed_pty_rechecks_the_level_after_a_wake() {
    for (bits, expected) in [
        (raven_proto_tty::READY_WRITABLE, 0),
        (raven_proto_tty::READY_READABLE, POLLIN),
        (raven_proto_tty::READY_HUP, POLLHUP),
    ] {
        let (platform, fd) = tty_ready_platform(raven_proto_tty::READY_WRITABLE);
        let backend = platform.backend();
        backend.tty_event(platform.get(fd).unwrap().handle(), Some(bits));
        let mut fds = pollin_entries(&[fd, fd]);
        let before = backend.open_handles();
        assert_eq!(
            poll(&platform, &mut fds, 40),
            Ok(if expected == 0 { 0 } else { 2 })
        );
        assert!(fds.iter().all(|entry| i32::from(entry.revents) == expected));
        assert_eq!(backend.open_handles(), before);
        assert!(backend.sleeps().is_empty());
    }
}

#[test]
fn subscribed_pty_releases_the_event_on_interrupt_and_skips_it_for_zero_timeout() {
    let (platform, fd) = tty_ready_platform(raven_proto_tty::READY_WRITABLE);
    let backend = platform.backend();
    backend.tty_event(platform.get(fd).unwrap().handle(), None);
    let mut fds = pollin_entries(&[fd]);
    let before = backend.open_handles();
    assert_eq!(poll(&platform, &mut fds, 0), Ok(0));
    assert_eq!(backend.handle_close_calls(), 0);
    backend.fail_next(crate::backend::Fault::EvqWait, Errno::EINTR);
    assert_eq!(poll(&platform, &mut fds, 100), Err(Errno::EINTR));
    assert_eq!(backend.open_handles(), before);
    assert_eq!(backend.handle_close_calls(), 1);
}

#[test]
fn a_terminal_with_no_data_is_not_reported_readable() {
    // The kernel's scheme-file fallback claims every live scheme file is readable; the tty
    // level must override it, or a poller issues a read that blocks in the server (S752-4a).
    let (platform, fd) = tty_ready_platform(raven_proto_tty::READY_WRITABLE);
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 0), Ok(0));
    assert_eq!(fds[0].revents, 0);
}

#[test]
fn a_terminal_with_data_is_reported_readable() {
    let bits = raven_proto_tty::READY_WRITABLE | raven_proto_tty::READY_READABLE;
    let (platform, fd) = tty_ready_platform(bits);
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 0), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLIN);
}

#[test]
fn a_terminal_reports_hangup_with_the_readable_level() {
    let bits = raven_proto_tty::READY_WRITABLE
        | raven_proto_tty::READY_READABLE
        | raven_proto_tty::READY_HUP;
    let (platform, fd) = tty_ready_platform(bits);
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 0), Ok(1));
    assert_eq!(fds[0].revents as i32, POLLIN | POLLHUP);
}

#[test]
fn a_terminal_without_data_times_out_without_a_spurious_event() {
    let (platform, fd) = tty_ready_platform(raven_proto_tty::READY_WRITABLE);
    let mut fds = [Pollfd {
        fd,
        events: POLLIN as i16,
        revents: 0,
    }];
    assert_eq!(poll(&platform, &mut fds, 5), Ok(0));
    assert_eq!(fds[0].revents, 0);
    assert!(
        !platform.backend().sleeps().is_empty(),
        "the level was re-probed"
    );
}

/// `count` distinct `/dev/tty` descriptors, each with its own kernel handle.
fn tty_fanout(count: usize) -> (Platform<FakeSys>, Vec<i32>, Vec<Handle>) {
    let fake = FakeSys::new();
    fake.tty(b"/dev/tty");
    let platform = Platform::new(fake);
    let mut fds = Vec::new();
    let mut handles = Vec::new();
    for _ in 0..count {
        let fd = platform
            .open(b"/dev/tty", fcntl::O_RDWR as u32, 0)
            .expect("open");
        let handle = platform.get(fd).expect("ref").handle();
        fds.push(fd);
        handles.push(handle);
    }
    (platform, fds, handles)
}

fn pollin_entries(fds: &[i32]) -> Vec<Pollfd> {
    fds.iter()
        .map(|fd| Pollfd {
            fd: *fd,
            events: POLLIN as i16,
            revents: 0,
        })
        .collect()
}

/// S946 R03: a ready set of distinct handles is registered once per handle, without a full OFD
/// clone per accessor and without the N(N-1)/2 linear registration search.
#[test]
fn fd_poll_ready_set_is_indexed_without_ofd_snapshots() {
    let (platform, fds, handles) = tty_fanout(8);
    for handle in handles {
        platform.backend().ready(handle, EV_READABLE);
    }
    let mut entries = pollin_entries(&fds);
    platform.reset_measure();
    assert_eq!(poll(&platform, &mut entries, 100), Ok(fds.len()));
    assert_eq!(
        platform.poll_comparisons(),
        0,
        "registrations must be indexed by the pinned handle"
    );
    assert_eq!(
        platform.ofd_snapshots(),
        0,
        "one coherent OFD view per operation, no snapshot clone"
    );
    for entry in &entries {
        assert_eq!(entry.revents as i32, POLLIN);
    }
}

/// S946 R03: the idle row has the same registration budget and no spurious readiness.
#[test]
fn fd_poll_idle_set_is_indexed_without_ofd_snapshots() {
    let (platform, fds, _handles) = tty_fanout(8);
    let mut entries = pollin_entries(&fds);
    platform.reset_measure();
    assert_eq!(poll(&platform, &mut entries, 0), Ok(0));
    assert_eq!(
        platform.poll_comparisons(),
        0,
        "registrations must be indexed by the pinned handle"
    );
    assert_eq!(
        platform.ofd_snapshots(),
        0,
        "one coherent OFD view per operation, no snapshot clone"
    );
    for entry in &entries {
        assert_eq!(entry.revents, 0);
    }
}

/// S946 R03: duplicate entries for one descriptor share the single registration for its handle,
/// and each entry keeps its own requested-direction verdict.
#[test]
fn fd_poll_duplicate_entries_share_one_registration() {
    let (platform, fds, handles) = tty_fanout(4);
    for handle in handles {
        platform.backend().ready(handle, EV_READABLE);
    }
    let mut entries = vec![
        Pollfd {
            fd: fds[0],
            events: POLLIN as i16,
            revents: 0,
        },
        Pollfd {
            fd: fds[0],
            events: POLLOUT as i16,
            revents: 0,
        },
        Pollfd {
            fd: fds[1],
            events: POLLIN as i16,
            revents: 0,
        },
        Pollfd {
            fd: fds[2],
            events: POLLIN as i16,
            revents: 0,
        },
        Pollfd {
            fd: fds[3],
            events: POLLIN as i16,
            revents: 0,
        },
    ];
    platform.reset_measure();
    assert_eq!(poll(&platform, &mut entries, 100), Ok(4));
    assert_eq!(
        platform.poll_comparisons(),
        0,
        "duplicate entries must not search the registration vector"
    );
    assert_eq!(
        platform.ofd_snapshots(),
        0,
        "one coherent OFD view per operation, no snapshot clone"
    );
    assert_eq!(entries[0].revents as i32, POLLIN);
    assert_eq!(
        entries[1].revents, 0,
        "the merged source is not POLLOUT-ready"
    );
}

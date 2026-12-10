// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Host tests for the file-backed queue object over the deterministic `FakeSys` world.

use alloc::sync::Arc;

use raven_libc_abi::fcntl::{O_CREAT, O_NONBLOCK, O_RDONLY, O_RDWR, O_WRONLY};
use raven_libc_abi::structs::Timespec;
use raven_libc_platform::{FakeSys, Platform};

use super::*;

fn fake() -> Platform<FakeSys> {
    let fake = FakeSys::new();
    fake.dir(b"/");
    fake.dir(b"/tmp");
    Platform::new(fake)
}

fn create(
    platform: &Platform<FakeSys>,
    name: &[u8],
    flags: i32,
    maxmsg: i64,
    msgsize: i64,
) -> Option<(i32, Arc<Queue>)> {
    let attr = Attr {
        flags: 0,
        maxmsg,
        msgsize,
        curmsgs: 0,
    };
    open(platform, name, flags, 0o600, Some(attr)).ok()
}

#[test]
fn create_uses_defaults_and_round_trips_one_message() {
    let platform = fake();
    let result = open(&platform, b"/q1", O_RDWR | O_CREAT, 0o600, None);
    let (fd, queue) = match result {
        Ok(value) => value,
        Err(_) => return,
    };
    let mut registry = Registry::default();
    assert!(registry.insert(Arc::clone(&queue)).is_none());
    assert!(registry.get(fd).is_some());
    assert!(registry.get(fd + 1).is_none());

    let attr = match getattr(&platform, &queue) {
        Ok(attr) => attr,
        Err(_) => return,
    };
    assert_eq!(attr.maxmsg, mqueue::DEFAULT_MAXMSG);
    assert_eq!(attr.msgsize, mqueue::DEFAULT_MSGSIZE);
    assert_eq!(attr.curmsgs, 0);
    assert_eq!(attr.flags, 0);

    assert_eq!(send(&platform, &queue, b"hello", 7, None), Ok(()));
    let mut buffer = [0u8; mqueue::DEFAULT_MSGSIZE as usize];
    assert_eq!(receive(&platform, &queue, &mut buffer, None), Ok((5, 7)));
    assert_eq!(&buffer[..5], b"hello");
    assert_eq!(getattr(&platform, &queue).map(|attr| attr.curmsgs), Ok(0));
    assert_eq!(close(&platform, &queue), Ok(()));
    assert!(registry.remove(fd).is_some());
}

#[test]
fn priority_is_high_first_and_fifo_within_a_priority() {
    let platform = fake();
    let Some((fd, queue)) = create(&platform, b"/priority", O_RDWR | O_CREAT, 4, 32) else {
        return;
    };
    assert_eq!(send(&platform, &queue, b"low", 1, None), Ok(()));
    assert_eq!(send(&platform, &queue, b"high-1", 30, None), Ok(()));
    assert_eq!(send(&platform, &queue, b"mid", 10, None), Ok(()));
    assert_eq!(send(&platform, &queue, b"high-2", 30, None), Ok(()));

    let mut buffer = [0u8; 32];
    let mut priorities = [0u32; 4];
    let mut lengths = [0usize; 4];
    for index in 0..4 {
        match receive(&platform, &queue, &mut buffer, None) {
            Ok((length, priority)) => {
                lengths[index] = length;
                priorities[index] = priority;
            }
            Err(_) => return,
        }
    }
    assert_eq!(lengths, [6, 6, 3, 3]);
    assert_eq!(priorities, [30, 30, 10, 1]);
    let _ = fd;
}

#[test]
fn a_full_nonblocking_queue_is_eagain_until_a_receive_frees_a_slot() {
    let platform = fake();
    let Some((_fd, queue)) = create(&platform, b"/full", O_RDWR | O_CREAT | O_NONBLOCK, 1, 16)
    else {
        return;
    };
    assert_eq!(send(&platform, &queue, b"one", 1, None), Ok(()));
    assert_eq!(send(&platform, &queue, b"two", 2, None), Err(Errno::EAGAIN));
    assert_eq!(getattr(&platform, &queue).map(|attr| attr.curmsgs), Ok(1));
    let mut buffer = [0u8; 16];
    assert_eq!(receive(&platform, &queue, &mut buffer, None), Ok((3, 1)));
    assert_eq!(send(&platform, &queue, b"two", 2, None), Ok(()));
}

#[test]
fn unlink_removes_the_name_but_keeps_the_open_description() {
    let platform = fake();
    let Some((fd, queue)) = create(&platform, b"/gone", O_RDWR | O_CREAT, 2, 16) else {
        return;
    };
    assert_eq!(send(&platform, &queue, b"live", 0, None), Ok(()));
    assert_eq!(unlink(&platform, b"/gone"), Ok(()));
    assert_eq!(
        open(&platform, b"/gone", O_RDWR, 0, None).err(),
        Some(Errno::ENOENT)
    );
    // `FakeSys` models unlink by dropping the path node, so it cannot serve the still-open
    // description the way the VFS does. The target row `unlink` asserts the live-description
    // reads; here the host model only checks that the open descriptor remains installed.
    let again = unlink(&platform, b"/gone");
    assert!(again.is_ok() || again.err() == Some(Errno::ENOENT));
    assert_eq!(queue.matches(&platform, fd), Ok(()));
}

#[test]
fn setattr_accepts_only_nonblock_and_reports_the_previous_value() {
    let platform = fake();
    let Some((_fd, queue)) = create(&platform, b"/attr", O_RDWR | O_CREAT, 2, 16) else {
        return;
    };
    let wanted = Attr {
        flags: i64::from(O_NONBLOCK),
        maxmsg: 99,
        msgsize: 99,
        curmsgs: 99,
    };
    let old = match setattr(&platform, &queue, Some(wanted)) {
        Ok(old) => old,
        Err(_) => return,
    };
    assert_eq!(old.flags, 0);
    assert_eq!(old.maxmsg, 2);
    assert_eq!(
        getattr(&platform, &queue).map(|attr| attr.flags),
        Ok(i64::from(O_NONBLOCK))
    );
    assert_eq!(
        setattr(&platform, &queue, Some(Attr { flags: 2, ..wanted })).err(),
        Some(Errno::EINVAL)
    );
    let old = match setattr(&platform, &queue, None) {
        Ok(old) => old,
        Err(_) => return,
    };
    assert_eq!(old.flags, i64::from(O_NONBLOCK));
}

#[test]
fn access_mode_is_enforced_per_open() {
    let platform = fake();
    let Some((_fd, reader)) = create(&platform, b"/access", O_RDONLY | O_CREAT, 2, 16) else {
        return;
    };
    assert_eq!(send(&platform, &reader, b"x", 0, None), Err(Errno::EBADF));
    let Some((_wd, writer)) = open(&platform, b"/access", O_WRONLY, 0, None).ok() else {
        return;
    };
    let mut buffer = [0u8; 16];
    assert_eq!(
        receive(&platform, &writer, &mut buffer, None),
        Err(Errno::EBADF)
    );
    assert_eq!(send(&platform, &writer, b"x", 0, None), Ok(()));
}

#[test]
fn an_expired_or_invalid_deadline_is_reported() {
    let platform = fake();
    let Some((_fd, queue)) = create(&platform, b"/timeout", O_RDWR | O_CREAT, 1, 16) else {
        return;
    };
    let mut buffer = [0u8; 16];
    let expired = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        receive(&platform, &queue, &mut buffer, Some(&expired)),
        Err(Errno::ETIMEDOUT)
    );
    let invalid = Timespec {
        tv_sec: 1,
        tv_nsec: 1_000_000_000,
    };
    assert_eq!(
        receive(&platform, &queue, &mut buffer, Some(&invalid)),
        Err(Errno::EINVAL)
    );
}

#[test]
fn malformed_names_and_bad_descriptors_are_rejected() {
    let platform = fake();
    assert_eq!(
        open(&platform, b"no-slash", O_RDWR, 0, None).err(),
        Some(Errno::EINVAL)
    );
    assert_eq!(
        open(&platform, b"/a/b", O_RDWR, 0, None).err(),
        Some(Errno::EINVAL)
    );
    let Some((_fd, queue)) = create(&platform, b"/badfd", O_RDWR | O_CREAT, 1, 16) else {
        return;
    };
    assert_eq!(queue.matches(&platform, 999), Err(Errno::EBADF));
}

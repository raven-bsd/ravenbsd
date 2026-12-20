// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the remote block backend's handle lifetime.

use super::*;

use core::cell::RefCell;
use std::rc::Rc;
use std::string::{String, ToString};
use std::vec::Vec;

use raven_abi::types::Handle;
use raven_proto_block::{
    INFO_LEN, REPLY_HEADER_LEN, Request, SECTOR_SIZE, encode_reply, write_reply_header,
};
use raven_scheme::{Client, Kernel};

const DEVICE: &str = "disk:0";

struct MockState {
    next: u32,
    attempts: usize,
    opens: Vec<(String, u32)>,
    closes: Vec<Handle>,
    read_calls: usize,
    write_calls: usize,
    flush_calls: usize,
    capacities: Vec<usize>,
    failures: u32,
    fail_open_at: Option<usize>,
    open_error: Errno,
    info: BlockInfo,
    pending_info: Option<BlockInfo>,
}

impl MockState {
    fn new(info: BlockInfo) -> Self {
        Self {
            next: 0,
            attempts: 0,
            opens: Vec::new(),
            closes: Vec::new(),
            read_calls: 0,
            write_calls: 0,
            flush_calls: 0,
            capacities: Vec::new(),
            failures: 0,
            fail_open_at: None,
            open_error: Errno::EIO,
            info,
            pending_info: None,
        }
    }
}

#[derive(Clone)]
struct MockKernel {
    state: Rc<RefCell<MockState>>,
}

impl MockKernel {
    fn new(info: BlockInfo) -> Self {
        Self {
            state: Rc::new(RefCell::new(MockState::new(info))),
        }
    }

    fn opens(&self) -> Vec<(String, u32)> {
        self.state.borrow().opens.clone()
    }

    fn closes(&self) -> Vec<Handle> {
        self.state.borrow().closes.clone()
    }

    fn read_calls(&self) -> usize {
        self.state.borrow().read_calls
    }

    fn write_calls(&self) -> usize {
        self.state.borrow().write_calls
    }

    fn flush_calls(&self) -> usize {
        self.state.borrow().flush_calls
    }

    fn capacities(&self) -> Vec<usize> {
        self.state.borrow().capacities.clone()
    }

    fn fail_next_call(&self) {
        self.state.borrow_mut().failures = 1;
    }

    fn fail_next_call_and_replace_info(&self, info: BlockInfo) {
        let mut state = self.state.borrow_mut();
        state.failures = 1;
        state.pending_info = Some(info);
    }

    fn fail_open_at(&self, attempt: usize, error: Errno) {
        let mut state = self.state.borrow_mut();
        state.fail_open_at = Some(attempt);
        state.open_error = error;
    }
}

impl Kernel for MockKernel {
    fn open(&self, path: &str, flags: u32) -> Result<Handle, Errno> {
        let mut state = self.state.borrow_mut();
        state.attempts += 1;
        if state.fail_open_at == Some(state.attempts) {
            return Err(state.open_error);
        }
        let handle = Handle(state.next + 1);
        state.next += 1;
        state.opens.push((path.to_string(), flags));
        Ok(handle)
    }

    fn close(&self, file: Handle) -> Result<(), Errno> {
        self.state.borrow_mut().closes.push(file);
        Ok(())
    }

    fn call(&self, _file: Handle, request: &[u8], response: &mut [u8]) -> Result<usize, Errno> {
        let mut state = self.state.borrow_mut();
        state.capacities.push(response.len());
        let request = Request::decode(request).map_err(|_| Errno::EPROTO)?;
        match request.op {
            Op::Read => state.read_calls += 1,
            Op::Write => state.write_calls += 1,
            Op::Flush => state.flush_calls += 1,
            Op::Info | Op::List | Op::Stats => {}
        }
        if state.failures > 0 {
            state.failures -= 1;
            if let Some(info) = state.pending_info.take() {
                state.info = info;
            }
            return Err(Errno::EIO);
        }
        match request.op {
            Op::Info => {
                let mut payload = [0u8; INFO_LEN];
                state.info.encode(&mut payload).map_err(|_| Errno::EPROTO)?;
                encode_reply(response, 0, &payload).map_err(|_| Errno::EPROTO)
            }
            Op::Read => {
                let bytes = request.count as usize * SECTOR_SIZE as usize;
                let end = REPLY_HEADER_LEN.checked_add(bytes).ok_or(Errno::EINVAL)?;
                if response.len() < end {
                    return Err(Errno::EINVAL);
                }
                let base = (request.sector as usize).wrapping_mul(SECTOR_SIZE as usize);
                for (index, byte) in response[REPLY_HEADER_LEN..end].iter_mut().enumerate() {
                    *byte = pattern(base.wrapping_add(index));
                }
                write_reply_header(response, 0, bytes).map_err(|_| Errno::EPROTO)?;
                Ok(end)
            }
            Op::Write | Op::Flush => encode_reply(response, 0, &[]).map_err(|_| Errno::EPROTO),
            Op::List | Op::Stats => Err(Errno::EPROTO),
        }
    }
}

fn pattern(offset: usize) -> u8 {
    (offset.wrapping_mul(31).wrapping_add(7) & 0xff) as u8
}

fn geometry(sectors: u64) -> BlockInfo {
    BlockInfo {
        sector_size: SECTOR_SIZE,
        read_only: 0,
        sectors,
        reserved: 0,
    }
}

fn open_disk(mock: &MockKernel) -> RemoteDisk<MockKernel> {
    RemoteDisk::open_with(Client::with_kernel(mock.clone()), DEVICE).unwrap()
}

#[test]
fn a_thousand_healthy_reads_keep_one_read_handle() {
    let mock = MockKernel::new(geometry(4096));
    let mut disk = open_disk(&mock);
    let mut buffer = [0u8; SECTOR_SIZE as usize];
    for sector in 0..1000u64 {
        let sector = sector % 4096;
        disk.read_sectors(sector, &mut buffer).unwrap();
        let base = (sector as usize) * SECTOR_SIZE as usize;
        assert_eq!(buffer[0], pattern(base));
        assert_eq!(buffer[buffer.len() - 1], pattern(base + buffer.len() - 1));
    }
    assert_eq!(mock.opens(), vec![(DEVICE.to_string(), OPEN_READ)]);
    assert!(mock.closes().is_empty());
}

#[test]
fn a_read_passes_the_exact_reply_capacity() {
    let mock = MockKernel::new(geometry(4096));
    let mut disk = open_disk(&mock);
    let mut buffer = [0u8; 8 * SECTOR_SIZE as usize];
    disk.read_sectors(0, &mut buffer).unwrap();
    assert_eq!(
        mock.capacities(),
        vec![
            REPLY_HEADER_LEN + INFO_LEN,
            REPLY_HEADER_LEN + 8 * SECTOR_SIZE as usize
        ]
    );
}

#[test]
fn a_write_uses_a_separate_authorized_handle() {
    let mock = MockKernel::new(geometry(4096));
    let mut disk = open_disk(&mock);
    disk.write_sectors(0, &[0x11; SECTOR_SIZE as usize])
        .unwrap();
    disk.write_sectors(1, &[0x22; SECTOR_SIZE as usize])
        .unwrap();
    assert_eq!(
        mock.opens(),
        vec![
            (DEVICE.to_string(), OPEN_READ),
            (DEVICE.to_string(), OPEN_READ_WRITE)
        ]
    );
    assert_eq!(mock.write_calls(), 2);
    assert!(mock.closes().is_empty());
}

#[test]
fn a_restart_reopens_and_refreshes_geometry() {
    let mock = MockKernel::new(geometry(4096));
    let mut disk = open_disk(&mock);
    mock.fail_next_call_and_replace_info(geometry(8192));
    let mut buffer = [0u8; SECTOR_SIZE as usize];
    disk.read_sectors(0, &mut buffer).unwrap();
    assert_eq!(disk.info().sectors, 8192);
    assert_eq!(mock.opens().len(), 2);
    assert_eq!(mock.closes().len(), 1);
}

#[test]
fn a_failed_reacquire_returns_the_open_error() {
    let mock = MockKernel::new(geometry(4096));
    let mut disk = open_disk(&mock);
    mock.fail_next_call_and_replace_info(geometry(4096));
    mock.fail_open_at(2, Errno::ENOENT);
    let mut buffer = [0u8; SECTOR_SIZE as usize];
    assert_eq!(disk.read_sectors(0, &mut buffer), Err(Errno::ENOENT));
    assert_eq!(mock.opens().len(), 1);
    assert_eq!(mock.closes().len(), 1);
    assert_eq!(mock.read_calls(), 1);
}

#[test]
fn an_uncertain_write_is_never_retried() {
    let mock = MockKernel::new(geometry(4096));
    let mut disk = open_disk(&mock);
    disk.write_sectors(0, &[0x11; SECTOR_SIZE as usize])
        .unwrap();
    mock.fail_next_call();
    assert_eq!(
        disk.write_sectors(1, &[0x22; SECTOR_SIZE as usize]),
        Err(Errno::EIO)
    );
    assert_eq!(mock.write_calls(), 2);
    assert_eq!(mock.opens().len(), 2);
    assert_eq!(mock.closes().len(), 2);
    disk.write_sectors(2, &[0x33; SECTOR_SIZE as usize])
        .unwrap();
    assert_eq!(mock.opens().len(), 3);
    assert_eq!(mock.write_calls(), 3);
}

#[test]
fn a_geometry_change_invalidates_the_old_write_handle() {
    let mock = MockKernel::new(geometry(4096));
    let mut disk = open_disk(&mock);
    disk.write_sectors(0, &[0x11; SECTOR_SIZE as usize])
        .unwrap();
    mock.fail_next_call_and_replace_info(geometry(8192));
    let mut buffer = [0u8; SECTOR_SIZE as usize];
    disk.read_sectors(0, &mut buffer).unwrap();
    assert_eq!(disk.info().sectors, 8192);
    assert_eq!(mock.closes().len(), 2);
    disk.write_sectors(0, &[0x22; SECTOR_SIZE as usize])
        .unwrap();
    assert_eq!(mock.opens().len(), 4);
}

#[test]
fn drop_closes_every_cached_handle() {
    let mock = MockKernel::new(geometry(4096));
    let mut disk = open_disk(&mock);
    disk.write_sectors(0, &[0x11; SECTOR_SIZE as usize])
        .unwrap();
    let opened = mock.opens().len();
    drop(disk);
    assert_eq!(mock.closes().len(), opened);
}

#[test]
fn a_failed_open_returns_the_open_error() {
    let mock = MockKernel::new(geometry(4096));
    mock.fail_open_at(1, Errno::EACCES);
    let result = RemoteDisk::open_with(Client::with_kernel(mock.clone()), DEVICE);
    assert_eq!(result.err(), Some(Errno::EACCES));
    assert!(mock.opens().is_empty());
}

#[test]
fn a_read_only_device_has_no_write_handle() {
    let mut info = geometry(4096);
    info.read_only = 1;
    let mock = MockKernel::new(info);
    let mut disk = open_disk(&mock);
    assert_eq!(
        disk.write_sectors(0, &[0x11; SECTOR_SIZE as usize]),
        Err(Errno::EROFS)
    );
    assert_eq!(mock.opens().len(), 1);
}

#[test]
fn a_flush_uses_the_read_handle_and_is_not_retried() {
    let mock = MockKernel::new(geometry(4096));
    let mut disk = open_disk(&mock);
    disk.flush().unwrap();
    mock.fail_next_call();
    assert_eq!(disk.flush(), Err(Errno::EIO));
    assert_eq!(mock.flush_calls(), 2);
    assert_eq!(mock.opens().len(), 1);
    assert_eq!(mock.closes().len(), 1);
}

#[test]
fn invalid_geometry_is_rejected() {
    let mock = MockKernel::new(geometry(0));
    let result = RemoteDisk::open_with(Client::with_kernel(mock.clone()), DEVICE);
    assert_eq!(result.err(), Some(Errno::EINVAL));
    assert_eq!(mock.opens().len(), 1);
}

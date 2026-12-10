// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the consumer state machine.

use core::cell::{Cell, RefCell};

use super::*;
use crate::abi::{CpuStats, PATH_BYTES, PATH_FAULT, PATH_TRUNCATED, ProbeInfo, Record, Target};

#[derive(Default)]
struct Fake {
    enabled: RefCell<Vec<u32>>,
    disabled: RefCell<Vec<u32>>,
    records: RefCell<Vec<Record>>,
    stats: RefCell<Vec<CpuStats>>,
    cleared: Cell<bool>,
    fail: Cell<bool>,
    read_fail: Cell<bool>,
    target: RefCell<Target>,
}

impl TraceKernel for Fake {
    fn probe_list(&self, out: &mut [ProbeInfo]) -> Result<usize, Errno> {
        if let Some(slot) = out.first_mut() {
            slot.id = 1;
            slot.provider[..7].copy_from_slice(b"syscall");
        }
        Ok(1)
    }

    fn enable(&self, probe: u32, _event: Handle) -> Result<(), Errno> {
        if self.fail.get() {
            return Err(Errno::EACCES);
        }
        self.enabled.borrow_mut().push(probe);
        Ok(())
    }

    fn disable(&self, probe: u32) -> Result<(), Errno> {
        self.disabled.borrow_mut().push(probe);
        Ok(())
    }

    fn read(&self, out: &mut [Record]) -> Result<usize, Errno> {
        if self.read_fail.get() {
            return Err(Errno::EIO);
        }
        let mut records = self.records.borrow_mut();
        let count = out.len().min(records.len());
        for (slot, record) in out.iter_mut().take(count).zip(records.drain(..count)) {
            *slot = record;
        }
        Ok(count)
    }

    fn stats(&self, out: &mut [CpuStats]) -> Result<usize, Errno> {
        let stats = self.stats.borrow();
        let count = out.len().min(stats.len());
        if let (Some(target), Some(source)) = (out.get_mut(..count), stats.get(..count)) {
            target.copy_from_slice(source);
        }
        Ok(count)
    }

    fn clear(&self) -> Result<(), Errno> {
        self.cleared.set(true);
        Ok(())
    }

    fn target(&self, target: Target) -> Result<(), Errno> {
        *self.target.borrow_mut() = target;
        Ok(())
    }
}

fn record(sequence: u64) -> Record {
    Record {
        sequence,
        probe: 1,
        syscall: 0x24,
        ..Record::default()
    }
}

fn record_from(sequence: u64, tid: u32) -> Record {
    Record {
        tid,
        ..record(sequence)
    }
}

#[test]
fn list_enable_disable_clear_round_trip() {
    let fake = Fake::default();
    let consumer = Consumer::new(fake);
    let mut probes = [ProbeInfo::default(); 2];
    assert_eq!(consumer.list_probes(&mut probes), Ok(1));
    assert_eq!(probes[0].id, 1);
    assert_eq!(consumer.enable(1), Ok(()));
    assert_eq!(consumer.disable(1), Ok(()));
    assert_eq!(consumer.clear(), Ok(()));
    assert_eq!(consumer.kernel.enabled.borrow().as_slice(), &[1]);
    assert_eq!(consumer.kernel.disabled.borrow().as_slice(), &[1]);
    assert!(consumer.kernel.cleared.get());
}

#[test]
fn read_and_drain_visit_every_record() {
    let fake = Fake::default();
    fake.records
        .borrow_mut()
        .extend([record(1), record(2), record(3)]);
    let consumer = Consumer::new(fake);
    let mut buffer = [Record::default(); 2];
    assert_eq!(consumer.read(&mut buffer), Ok(2));
    assert_eq!(buffer[0].sequence, 1);
    assert_eq!(buffer[1].sequence, 2);
    let mut seen = Vec::new();
    assert_eq!(
        consumer.drain(&mut buffer, 4, |record| seen.push(record.sequence)),
        Ok(1)
    );
    assert_eq!(seen, [3]);
}

#[test]
fn errors_propagate() {
    let fake = Fake::default();
    fake.fail.set(true);
    let consumer = Consumer::new(fake);
    assert_eq!(consumer.enable(1), Err(Errno::EACCES));
}

#[test]
fn trace_selects_one_thread_exactly() {
    let fake = Fake::default();
    fake.records.borrow_mut().extend([
        record_from(1, 3),
        record_from(2, 4),
        record_from(3, 3),
        record_from(4, 4),
    ]);
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    assert_eq!(
        consumer.trace(10, Some(3), &mut text),
        Ok(TraceTally { read: 4, shown: 2 })
    );
    assert_eq!(text.lines().count(), 2);
    assert!(text.lines().all(|line| line.contains("tid=3 ")));
    assert!(!text.contains("tid=4 "));
}

#[test]
fn trace_writes_all_threads_without_a_filter() {
    let fake = Fake::default();
    fake.records
        .borrow_mut()
        .extend([record_from(1, 3), record_from(2, 4)]);
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    assert_eq!(
        consumer.trace(10, None, &mut text),
        Ok(TraceTally { read: 2, shown: 2 })
    );
    assert_eq!(text.lines().count(), 2);
}

#[test]
fn finite_trace_preserves_unread_matching_records() {
    let fake = Fake::default();
    fake.records
        .borrow_mut()
        .extend([record_from(1, 5), record_from(2, 5), record_from(3, 5)]);
    let consumer = Consumer::new(fake);
    let mut first = String::new();
    consumer.trace(2, Some(5), &mut first).unwrap();
    let mut second = String::new();
    assert_eq!(consumer.trace(1, Some(5), &mut second).unwrap().shown, 1);
}

#[test]
fn trace_stops_at_the_finite_count() {
    let fake = Fake::default();
    fake.records
        .borrow_mut()
        .extend([record_from(1, 5), record_from(2, 5), record_from(3, 5)]);
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    assert_eq!(
        consumer.trace(2, Some(5), &mut text),
        Ok(TraceTally { read: 2, shown: 2 })
    );
    assert_eq!(text.lines().count(), 2);
}

#[test]
fn trace_reads_zero_records_for_a_zero_count() {
    let fake = Fake::default();
    fake.records.borrow_mut().push(record(1));
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    assert_eq!(
        consumer.trace(0, None, &mut text),
        Ok(TraceTally::default())
    );
    assert!(text.is_empty());
    assert_eq!(consumer.kernel.records.borrow().len(), 1);
}

#[test]
fn trace_propagates_read_errors() {
    let fake = Fake::default();
    fake.read_fail.set(true);
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    assert_eq!(consumer.trace(1, Some(1), &mut text), Err(Errno::EIO));
}

#[test]
fn stats_are_copied() {
    let fake = Fake::default();
    fake.stats.borrow_mut().push(CpuStats {
        produced: 10,
        consumed: 9,
        dropped: 1,
        capacity: 4096,
    });
    let consumer = Consumer::new(fake);
    let mut stats = [CpuStats::default(); 2];
    assert_eq!(consumer.stats(&mut stats), Ok(1));
    assert_eq!(stats[0].produced, 10);
    assert_eq!(stats[0].capacity, 4096);
}

#[test]
fn format_record_renders_the_syscall_return() {
    let mut text = String::new();
    let mut record = record(2);
    record.probe = 2;
    record.cpu = 0;
    record.tid = 7;
    record.timestamp_ns = 1234;
    record.arg0 = (-78i64) as u64;
    record.arg1 = 78;
    assert_eq!(format_record(&record, &mut text), Ok(()));
    assert_eq!(
        text,
        "cpu=0 probe=2 tid=7 syscall=36 ret=-78 errno=78 ts=1234"
    );
}

#[test]
fn format_record_is_stable() {
    let mut text = String::new();
    let mut record = record(1);
    record.cpu = 2;
    record.tid = 7;
    record.timestamp_ns = 1234;
    record.arg0 = 1;
    record.arg1 = 2;
    assert_eq!(format_record(&record, &mut text), Ok(()));
    assert_eq!(
        text,
        "cpu=2 probe=1 tid=7 syscall=36 ts=1234 args=0x1,0x2,0x0,0x0"
    );
}

fn pathed_entry(tid: u32, pid: u32, path: &str) -> Record {
    let mut record = Record {
        probe: 1,
        syscall: 0x61,
        tid,
        pid,
        ..Record::default()
    };
    let bytes = path.as_bytes();
    let length = bytes.len().min(PATH_BYTES);
    record.path[..length].copy_from_slice(&bytes[..length]);
    record.path_len = length as u8;
    record.arg0 = 0x1000;
    record.arg1 = 0x2;
    record.arg2 = 0x1b6;
    record
}

fn pathed_return(tid: u32, pid: u32, ret: i64, errno: u16) -> Record {
    Record {
        probe: 2,
        syscall: 0x61,
        tid,
        pid,
        arg0: ret as u64,
        arg1: u64::from(errno),
        ..Record::default()
    }
}

#[test]
fn trace_strace_prints_a_completed_path_call() {
    let fake = Fake::default();
    fake.records.borrow_mut().extend([
        pathed_entry(7, 41, "/k600-150-absent-open"),
        pathed_return(7, 41, -2, 2),
    ]);
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    let tally = consumer
        .trace_strace(10, Target::new(41, 0), &mut text)
        .expect("trace");
    assert_eq!(tally.read, 2);
    assert_eq!(tally.shown, 1);
    assert_eq!(
        text,
        "[pid=41 ppid=0 tid=7] open(\"/k600-150-absent-open\", 0x2, 0x1b6) = -2 errno=2 (no such file or directory)\n"
    );
}

#[test]
fn trace_strace_live_prints_the_entry_before_the_return() {
    let fake = Fake::default();
    fake.records.borrow_mut().extend([
        pathed_entry(7, 41, "/live"),
        pathed_return(7, 41, -2, 2),
    ]);
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    let tally = consumer
        .trace_strace_live(10, Target::new(41, 0), &mut text)
        .expect("trace");
    assert_eq!(tally.read, 2);
    assert_eq!(tally.shown, 1);
    assert!(
        text.contains("[pid=41 ppid=0 tid=7] open(\"/live\", 0x2, 0x1b6) <unfinished>\n"),
        "entry line missing: {text}"
    );
    assert!(
        text.contains("[pid=41 ppid=0 tid=7] open(\"/live\", 0x2, 0x1b6) = -2 errno=2"),
        "return line missing: {text}"
    );
}

#[test]
fn trace_strace_live_keeps_a_blocked_entry_visible() {
    let fake = Fake::default();
    fake.records
        .borrow_mut()
        .push(pathed_entry(7, 41, "/blocked"));
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    let tally = consumer
        .trace_strace_live(10, Target::new(41, 0), &mut text)
        .expect("trace");
    assert_eq!(tally.read, 1);
    assert_eq!(tally.shown, 1);
    assert_eq!(
        text,
        "[pid=41 ppid=0 tid=7] open(\"/blocked\", 0x2, 0x1b6) <unfinished>\n"
    );
}

#[test]
fn trace_strace_never_prints_a_foreign_process() {
    let fake = Fake::default();
    fake.records.borrow_mut().extend([
        pathed_entry(7, 41, "/target"),
        pathed_return(7, 41, -2, 2),
        pathed_entry(8, 42, "/other"),
        pathed_return(8, 42, -2, 2),
    ]);
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    let tally = consumer
        .trace_strace(10, Target::new(41, 0), &mut text)
        .expect("trace");
    assert_eq!(tally.shown, 1);
    assert!(text.contains("/target"));
    assert!(!text.contains("/other"));
}

#[test]
fn trace_strace_follows_a_direct_child() {
    let fake = Fake::default();
    let mut entry = pathed_entry(9, 50, "/child/path");
    entry.ppid = 41;
    let mut returned = pathed_return(9, 50, -2, 2);
    returned.ppid = 41;
    fake.records.borrow_mut().extend([entry, returned]);
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    let tally = consumer
        .trace_strace(10, Target::following(41, 0), &mut text)
        .expect("trace");
    assert_eq!(tally.shown, 1);
    assert!(text.contains("[pid=50 ppid=41 tid=9] open(\"/child/path\""));
}

#[test]
fn a_non_following_target_drops_the_child() {
    let fake = Fake::default();
    let mut entry = pathed_entry(9, 50, "/child/path");
    entry.ppid = 41;
    let mut returned = pathed_return(9, 50, -2, 2);
    returned.ppid = 41;
    fake.records.borrow_mut().extend([entry, returned]);
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    let tally = consumer
        .trace_strace(10, Target::new(41, 0), &mut text)
        .expect("trace");
    assert_eq!(tally.shown, 0);
    assert!(text.is_empty());
}

#[test]
fn trace_strace_filters_one_thread() {
    let fake = Fake::default();
    fake.records.borrow_mut().extend([
        pathed_entry(7, 41, "/one"),
        pathed_return(7, 41, 3, 0),
        pathed_entry(8, 41, "/two"),
        pathed_return(8, 41, 3, 0),
    ]);
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    let tally = consumer
        .trace_strace(10, Target::new(0, 7), &mut text)
        .expect("trace");
    assert_eq!(tally.shown, 1);
    assert!(text.contains("/one"));
    assert!(!text.contains("/two"));
}

#[test]
fn trace_strace_prints_success_without_an_errno() {
    let fake = Fake::default();
    fake.records
        .borrow_mut()
        .extend([pathed_entry(7, 41, "/etc/motd"), pathed_return(7, 41, 5, 0)]);
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    consumer
        .trace_strace(10, Target::new(41, 0), &mut text)
        .expect("trace");
    assert_eq!(
        text,
        "[pid=41 ppid=0 tid=7] open(\"/etc/motd\", 0x2, 0x1b6) = 5\n"
    );
}

#[test]
fn a_return_without_its_entry_still_prints_the_name_and_result() {
    let fake = Fake::default();
    fake.records
        .borrow_mut()
        .push(pathed_return(7, 41, -13, 13));
    let consumer = Consumer::new(fake);
    let mut text = String::new();
    let tally = consumer
        .trace_strace(10, Target::new(41, 0), &mut text)
        .expect("trace");
    assert_eq!(tally.shown, 1);
    assert!(text.starts_with("[pid=41 ppid=0 tid=7] open(\"\""));
    assert!(text.contains("= -13 errno=13"));
}

#[test]
fn format_strace_marks_a_truncated_path() {
    let call = StraceCall {
        pid: 1,
        ppid: 0,
        tid: 2,
        name: "open",
        path: "/very/long",
        path_flags: PATH_TRUNCATED,
        args: [0, 1, 2, 3],
        has_path: true,
        exec_request: false,
        ret: -2,
        errno: 2,
    };
    let mut text = String::new();
    assert_eq!(format_strace(&call, &mut text), Ok(()));
    assert!(text.contains("\"/very/long...\""));
}

#[test]
fn format_strace_renders_a_faulted_pointer_as_an_empty_field() {
    let call = StraceCall {
        pid: 1,
        ppid: 0,
        tid: 2,
        name: "open",
        path: "",
        path_flags: PATH_FAULT,
        args: [0, 0, 0, 0],
        has_path: true,
        exec_request: false,
        ret: -14,
        errno: 14,
    };
    let mut text = String::new();
    assert_eq!(format_strace(&call, &mut text), Ok(()));
    assert!(text.contains("\"<fault>\""));
    assert!(text.contains("= -14 errno=14"));
}

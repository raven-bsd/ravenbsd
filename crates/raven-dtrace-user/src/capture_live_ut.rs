// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::capture_report::{Health, Transcript};
use alloc::{string::String, vec::Vec};
use raven_dtrace_core::capture_serial::parse;

#[derive(Default)]
struct Fake {
    now: u64,
    start: u64,
    deadline: u64,
    reads: u64,
    ends: u64,
    sealed: bool,
    cut: u64,
    fail_read: bool,
    flood: bool,
    produced: u64,
    popped: u64,
    emitted_at: Vec<u64>,
}

impl Backend for Fake {
    type Error = &'static str;
    fn begin(&mut self, _: Selection, ms: u64) -> Result<u64, Self::Error> {
        self.start = self.now;
        self.deadline = self.now + ms * 1_000_000;
        Ok(1)
    }
    fn info(&mut self, _: u64) -> Result<CaptureInfo, Self::Error> {
        let mut info = CaptureInfo {
            state: if self.sealed { 2 } else { 1 },
            generation: 1,
            start_ns: self.start,
            deadline_ns: self.deadline,
            sample_ns: self.now,
            cut_ns: self.cut,
            attempts: self.produced,
            pending: self.produced - self.popped,
            ..CaptureInfo::default()
        };
        info.cpus[0].pushed = self.produced;
        info.cpus[0].popped = self.popped;
        Ok(info)
    }
    fn read(&mut self, _: u64, out: &mut [CaptureRecord]) -> Result<usize, Self::Error> {
        self.reads += 1;
        if self.fail_read {
            return Err("read failed");
        }
        if self.now == self.start {
            return Ok(0); // An initially empty drain is not EOF.
        }
        if self.produced == 0 {
            self.produced = if self.flood { 1000 } else { 1 };
        }
        let count = (self.produced - self.popped).min(out.len() as u64) as usize;
        if count != 0 {
            self.emitted_at.push(self.now);
        }
        for event in out.iter_mut().take(count) {
            self.popped += 1;
            *event = CaptureRecord {
                seq: self.popped,
                ns: self.start + 1,
                root: self.popped,
                id: self.popped,
                pid: 42,
                tid: 8,
                kind: 1,
                ..CaptureRecord::default()
            };
        }
        Ok(count)
    }
    fn seal(&mut self, _: u64) -> Result<(), Self::Error> {
        self.sealed = true;
        self.cut = self.now.min(self.deadline);
        Ok(())
    }
    fn end(&mut self, _: u64) -> Result<(), Self::Error> {
        self.ends += 1;
        Ok(())
    }
    fn now_ns(&mut self) -> Result<u64, Self::Error> {
        Ok(self.now)
    }
    fn sleep_ns(&mut self, ns: u64) -> Result<(), Self::Error> {
        self.now += ns;
        Ok(())
    }
}

#[test]
fn buffered_capture_stops_and_exports_a_clean_footer() {
    let mut backend = Fake {
        now: 1,
        ..Fake::default()
    };
    let mut text = String::new();
    assert_eq!(
        capture_buffered(&mut backend, &mut text, Selection::Pid(42, true), 5, || {
            true
        }),
        Ok(Outcome::Clean)
    );
    assert_eq!(backend.ends, 1);
    let mut transcript = Transcript::default();
    for line in text.split_inclusive('\n') {
        transcript.push(line.as_bytes());
    }
    let capture = transcript.finish().unwrap();
    assert_eq!(capture.begin.unwrap().flags, 1);
    assert_eq!(capture.end.unwrap().reason, Reason::Stop);
}

#[test]
fn buffered_capture_caps_retained_events_and_accounts_for_the_remainder() {
    let mut backend = Fake {
        produced: 5000,
        ..Fake::default()
    };
    let mut text = String::new();
    assert_eq!(
        capture_buffered(
            &mut backend,
            &mut text,
            Selection::Pid(42, false),
            5,
            || false
        ),
        Ok(Outcome::Lossy)
    );
    assert_eq!(backend.ends, 1);
    let mut transcript = Transcript::default();
    for line in text.split_inclusive('\n') {
        transcript.push(line.as_bytes());
    }
    let capture = transcript.finish().unwrap();
    assert_eq!(capture.health, Health::Lossy);
    assert_eq!(capture.records.len(), crate::capture_report::REPORT_RECORDS);
    assert_eq!(capture.end.unwrap().discard, 904);
}

#[test]
fn empty_initial_read_is_not_eof_and_seal_precedes_footer_and_release() {
    let mut backend = Fake::default();
    let mut text = String::new();
    assert_eq!(
        capture(&mut backend, &mut text, Selection::Pid(42, false), 1),
        Ok(Outcome::Clean)
    );
    assert!(backend.sealed);
    assert_eq!(backend.ends, 1);
    assert!(backend.reads > 1);
    assert!(backend.now >= backend.deadline);
    let frames: Vec<_> = text
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            parse(alloc::format!("{line}\n").as_bytes())
                .unwrap()
                .unwrap()
        })
        .collect();
    assert!(matches!(frames[0], Frame::Begin(_)));
    assert!(matches!(frames[1], Frame::Event(1, _)));
    assert!(matches!(frames.last(), Some(Frame::End(end)) if end.emitted == 1 && end.discard == 0));
}

#[test]
fn slow_export_has_bounded_final_drain_and_explicit_discard() {
    let mut backend = Fake {
        flood: true,
        ..Fake::default()
    };
    let mut text = String::new();
    assert_eq!(
        capture(&mut backend, &mut text, Selection::Pid(42, false), 1),
        Ok(Outcome::Lossy)
    );
    assert!(backend.now <= backend.deadline + 5_000_000_000);
    assert!(backend.popped < backend.produced);
    assert_eq!(backend.ends, 1);
    assert!(
        backend
            .emitted_at
            .windows(2)
            .all(|pair| pair[1] - pair[0] >= CADENCE_NS)
    );
    let footer = text.lines().last().unwrap();
    let parsed = parse(alloc::format!("{footer}\n").as_bytes())
        .unwrap()
        .unwrap();
    assert!(
        matches!(parsed, Frame::End(end) if end.reason == Reason::Budget
        && end.discard == backend.produced - backend.popped)
    );
}

#[test]
fn backend_failure_does_not_forge_a_footer_or_keep_the_reservation() {
    let mut backend = Fake {
        fail_read: true,
        ..Fake::default()
    };
    let mut text = String::new();
    assert_eq!(
        capture(&mut backend, &mut text, Selection::Pid(42, false), 1),
        Err(Error::Backend("read failed"))
    );
    assert_eq!(backend.ends, 1);
    assert!(!text.contains("DTR1 END"));
}

#[test]
fn console_failure_releases_once_without_a_fabricated_footer() {
    struct Broken;
    impl Write for Broken {
        fn write_str(&mut self, _: &str) -> core::fmt::Result {
            Err(core::fmt::Error)
        }
    }
    let mut backend = Fake::default();
    assert_eq!(
        capture(&mut backend, &mut Broken, Selection::Pid(42, false), 1),
        Err(Error::Output)
    );
    assert_eq!(backend.ends, 1);
    assert_eq!(backend.reads, 0);
}

#[test]
fn background_export_survives_unterminated_console_redraws() {
    struct Console(String);
    impl Write for Console {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            self.0.push_str(text);
            self.0.push_str("\r\x1b[Jraven# \r\x1b[7C");
            Ok(())
        }
    }
    let mut sink = Console(String::from("raven# \r\x1b[7C"));
    let mut backend = Fake::default();
    assert_eq!(
        capture(&mut backend, &mut sink, Selection::Pid(42, false), 1),
        Ok(Outcome::Clean)
    );
    let mut transcript = Transcript::default();
    for line in sink.0.split_inclusive('\n') {
        assert!(transcript.push(line.as_bytes()).is_none());
    }
    let report = transcript
        .finish()
        .expect("background capture was hidden by console redraw");
    assert_eq!(
        report.health,
        Health::Clean,
        "console redraw corrupted capture framing"
    );
    assert_eq!(report.records.len(), 1);
}

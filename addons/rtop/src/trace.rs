// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use crate::model::Process;
use raven_dtrace_core::capture::CaptureRecord;
use raven_dtrace_user::{
    capture_report::{Capture, Health, Transcript, event_name, role_name},
    syscall_name,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) struct TraceSummary {
    pub(crate) health: Health,
    pub(crate) rows: Vec<TraceRow>,
    capture: Capture,
    waits: Vec<(u64, u64, u64, u64)>,
    roots: Vec<u64>,
}

#[derive(Default)]
pub(crate) struct TraceRow {
    pub(crate) pid: u64,
    pub(crate) syscall: u32,
    pub(crate) completed: u64,
    pub(crate) errors: u64,
    pub(crate) total_ns: u64,
    pub(crate) max_ns: u64,
    histogram: [u64; 6],
}

pub(crate) fn load(path: &Path) -> io::Result<TraceSummary> {
    const LIMIT: u64 = 16 * 1024 * 1024;
    let file = File::open(path)?;
    if file.metadata()?.len() > LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "trace log exceeds 16 MiB",
        ));
    }
    parse(BufReader::new(file.take(LIMIT)))
}

fn parse(mut reader: impl BufRead) -> io::Result<TraceSummary> {
    let mut trace = Transcript::default();
    let mut previous = None;
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? != 0 {
        if let Some(capture) = trace.push(&line) {
            previous = Some(capture);
        }
        line.clear();
    }
    trace.finish().or(previous).map(summary).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "no Raven DTrace capture in the log",
        )
    })
}

pub(crate) fn summary(capture: Capture) -> TraceSummary {
    let mut starts = BTreeMap::new();
    let mut groups = BTreeMap::new();
    let mut parked = BTreeMap::new();
    let mut waits = BTreeMap::<u64, (u64, u64, u64)>::new();
    let mut roots = BTreeSet::new();
    for event in &capture.records {
        if event.root != 0 && (3..=14).contains(&event.kind) {
            roots.insert(event.root);
        }
        let wait_key = (event.pid, event.tid, event.id);
        if event.kind == 9 {
            parked.insert(wait_key, event.ns);
        } else if event.kind == 11
            && let Some(start) = parked.remove(&wait_key)
            && let Some(duration) = event.ns.checked_sub(start)
        {
            let (count, total, longest) = waits.entry(event.pid).or_default();
            *count += 1;
            *total = total.saturating_add(duration);
            *longest = (*longest).max(duration);
        }
        let key = (event.pid, event.tid, event.id, event.op);
        if event.kind == 1 {
            starts.insert(key, event.ns);
        } else if event.kind == 2
            && let Some(start) = starts.remove(&key)
            && let Some(duration) = event.ns.checked_sub(start)
        {
            let row = groups
                .entry((event.pid, event.op))
                .or_insert_with(|| TraceRow {
                    pid: event.pid,
                    syscall: event.op,
                    ..TraceRow::default()
                });
            row.completed += 1;
            row.errors += u64::from(event.status != 0);
            row.total_ns = row.total_ns.saturating_add(duration);
            row.max_ns = row.max_ns.max(duration);
            row.histogram[match duration {
                ..10_000 => 0,
                10_000..100_000 => 1,
                100_000..1_000_000 => 2,
                1_000_000..10_000_000 => 3,
                10_000_000..100_000_000 => 4,
                _ => 5,
            }] += 1;
        }
    }
    let mut rows: Vec<_> = groups.into_values().collect();
    rows.sort_by_key(|row| (std::cmp::Reverse(row.max_ns), row.pid, row.syscall));
    let mut waits: Vec<_> = waits
        .into_iter()
        .map(|(pid, (count, total, longest))| (pid, count, total, longest))
        .collect();
    waits.sort_by_key(|&(pid, _, _, longest)| (std::cmp::Reverse(longest), pid));
    TraceSummary {
        health: capture.health,
        rows,
        capture,
        waits,
        roots: roots.into_iter().collect(),
    }
}

#[derive(Default)]
enum Tab {
    #[default]
    Syscalls,
    Histogram,
    Waits,
    Requests,
    Timeline,
}

pub(crate) struct TracePane {
    pub(crate) report: Option<TraceSummary>,
    transcript: Option<String>,
    task: Option<Task>,
    note: String,
    duration: u8,
    follow: bool,
    tab: Tab,
    offset: usize,
    request: usize,
}

impl Default for TracePane {
    fn default() -> Self {
        Self {
            report: None,
            transcript: None,
            task: None,
            note: String::new(),
            duration: 5,
            follow: false,
            tab: Tab::default(),
            offset: 0,
            request: 0,
        }
    }
}

impl TracePane {
    pub(crate) fn running(&self) -> bool {
        self.task.is_some()
    }

    pub(crate) fn update(&mut self) -> bool {
        if !self
            .task
            .as_ref()
            .is_some_and(|task| task.result.is_finished())
        {
            return false;
        }
        let Some(task) = self.task.take() else {
            return false;
        };
        match task.result.join() {
            Ok(Ok((report, text))) => {
                self.report = Some(report);
                self.transcript = Some(text);
                self.offset = 0;
                self.request = 0;
                self.note = String::new();
            }
            Ok(Err(message)) => self.note = message,
            Err(_) => self.note = "Capture worker stopped unexpectedly".to_owned(),
        }
        true
    }

    pub(crate) fn start_or_stop(&mut self, target: Option<(u32, u64, String)>) {
        if let Some(task) = &self.task {
            task.stop.store(true, Ordering::Release);
            self.note = "Stopping capture…".to_owned();
            return;
        }
        let Some((pid, start, name)) = target else {
            self.note = "Select a process before starting a capture".to_owned();
            return;
        };
        if !cfg!(target_os = "ravenbsd") {
            self.note = "Live capture requires RavenBSD; use --trace-log for replay".to_owned();
            return;
        }
        if pid == std::process::id() {
            self.note = "Use an external DTrace session to trace this rtop instance".to_owned();
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&stop);
        let (duration, follow) = (self.duration, self.follow);
        match std::thread::Builder::new()
            .name("rtop-dtrace".to_owned())
            .spawn(move || record(pid, start, duration, follow, &cancelled))
        {
            Ok(result) => {
                self.task = Some(Task { stop, result });
                self.note = format!("Recording PID {pid} ({name}) for up to {duration}s");
            }
            Err(error) => self.note = format!("Could not start capture: {error}"),
        }
    }

    pub(crate) fn save(&mut self) {
        let Some(text) = &self.transcript else {
            self.note = "No live recording to save".to_owned();
            return;
        };
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let path = format!(
            "rtop-trace-{}-{}.log",
            std::process::id(),
            timestamp.as_nanos()
        );
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(mut file) => match file.write_all(text.as_bytes()) {
                Ok(()) => self.note = format!("Saved {path}"),
                Err(error) => {
                    let _ = std::fs::remove_file(&path);
                    self.note = format!("Could not save capture: {error}");
                }
            },
            Err(error) => self.note = format!("Could not save capture: {error}"),
        }
    }

    pub(crate) fn duration(&mut self) {
        if !self.running() {
            self.duration = match self.duration {
                1 => 5,
                5 => 10,
                _ => 1,
            };
        }
    }

    pub(crate) fn toggle_follow(&mut self) {
        if !self.running() {
            self.follow = !self.follow;
        }
    }

    pub(crate) fn next_tab(&mut self) {
        self.tab = match self.tab {
            Tab::Syscalls => Tab::Histogram,
            Tab::Histogram => Tab::Waits,
            Tab::Waits => Tab::Requests,
            Tab::Requests => Tab::Timeline,
            Tab::Timeline => Tab::Syscalls,
        };
        self.offset = 0;
    }

    pub(crate) fn scroll(&mut self, step: isize) {
        let Some(report) = &self.report else {
            return;
        };
        let count = match self.tab {
            Tab::Syscalls | Tab::Histogram => report.rows.len(),
            Tab::Waits => report.waits.len(),
            Tab::Requests => self.root(report).map_or(0, |root| {
                report
                    .capture
                    .records
                    .iter()
                    .filter(|event| event.root == root)
                    .count()
            }),
            Tab::Timeline => report.capture.records.len(),
        };
        self.offset = self
            .offset
            .saturating_add_signed(step)
            .min(count.saturating_sub(1));
    }

    pub(crate) fn move_request(&mut self, step: isize) {
        if let Some(report) = &self.report {
            self.request = self
                .request
                .saturating_add_signed(step)
                .min(report.roots.len().saturating_sub(1));
            self.offset = 0;
        }
    }

    fn root(&self, report: &TraceSummary) -> Option<u64> {
        report.roots.get(self.request).copied()
    }

    pub(crate) fn lines(&self, selected: Option<&Process>, height: usize) -> Vec<String> {
        let mut lines = Vec::new();
        if self.running() {
            lines.push("Enter stop  t dashboard  (sampling continues)".to_owned());
        } else {
            let children = if self.follow { " + children" } else { "" };
            lines.push(format!(
                "Enter capture  d {}s  f follow{}  v view  s save  t back",
                self.duration, children,
            ));
        }
        if !self.note.is_empty() {
            lines.push(self.note.clone());
        } else if let Some(process) = selected {
            lines.push(format!("Target PID {} ({})", process.pid, process.command));
        }
        if self.running() {
            return lines;
        }
        let Some(report) = &self.report else {
            return lines;
        };
        let capture = &report.capture;
        if let Some(end) = capture.end {
            let target = capture.begin.map_or(0, |begin| begin.target);
            lines.push(format!(
                "{:?} target={}  events={}/{}  lost={}  coverage={}",
                report.health,
                target,
                end.emitted,
                end.attempts,
                end.accounted_holes().unwrap_or(0),
                end.coverage
            ));
        } else {
            lines.push("Incomplete capture: no final accounting".to_owned());
        }
        match self.tab {
            Tab::Syscalls => {
                lines.push(
                    "PID  SYSCALL         COUNT ERR    AVG us    MAX us (elapsed)".to_owned(),
                );
                if report.rows.is_empty() {
                    lines.push("No complete syscall pairs recorded".to_owned());
                }
                extend_rows(
                    &mut lines,
                    report.rows.iter().map(|row| {
                        format!(
                            "{:>5} {:<15} {:>5} {:>3} {:>9.2} {:>9.2}",
                            row.pid,
                            call_name(row.syscall),
                            row.completed,
                            row.errors,
                            row.total_ns as f64 / row.completed as f64 / 1000.0,
                            row.max_ns as f64 / 1000.0,
                        )
                    }),
                    self.offset,
                    height,
                );
            }
            Tab::Histogram => {
                lines.push("PID  SYSCALL       <10us <100us <1ms <10ms <100ms >=100ms".to_owned());
                extend_rows(
                    &mut lines,
                    report.rows.iter().map(|row| {
                        let [a, b, c, d, e, f] = row.histogram;
                        format!(
                            "{:>5} {:<13} {a:>5} {b:>6} {c:>4} {d:>5} {e:>6} {f:>7}",
                            row.pid,
                            call_name(row.syscall)
                        )
                    }),
                    self.offset,
                    height,
                );
            }
            Tab::Waits => {
                lines.push("PID  PARK→RESUME  COUNT   TOTAL us      MAX us".to_owned());
                extend_rows(
                    &mut lines,
                    report.waits.iter().map(|&(pid, count, total, max)| {
                        format!(
                            "{pid:>5} {:>17} {:>11.2} {:>11.2}",
                            count,
                            total as f64 / 1000.0,
                            max as f64 / 1000.0
                        )
                    }),
                    self.offset,
                    height,
                );
            }
            Tab::Requests => {
                if let Some(root) = self.root(report) {
                    let diagnosis = capture.diagnose(root);
                    let coverage = if diagnosis.coverage_incomplete {
                        " (partial)"
                    } else {
                        ""
                    };
                    lines.push(format!(
                        "[ ] request {root}  {:?}{coverage}",
                        diagnosis.diagnosis
                    ));
                    extend_rows(
                        &mut lines,
                        capture
                            .records
                            .iter()
                            .filter(|event| event.root == root)
                            .map(|event| event_line(event, capture)),
                        self.offset,
                        height,
                    );
                } else {
                    lines.push("No request chains recorded".to_owned());
                }
            }
            Tab::Timeline => {
                lines.push("TIMELINE (relative us)".to_owned());
                extend_rows(
                    &mut lines,
                    capture
                        .records
                        .iter()
                        .map(|event| event_line(event, capture)),
                    self.offset,
                    height,
                );
            }
        }
        lines
    }
}

fn extend_rows(
    lines: &mut Vec<String>,
    rows: impl Iterator<Item = String>,
    offset: usize,
    height: usize,
) {
    lines.extend(rows.skip(offset).take(height.saturating_sub(lines.len())));
}

fn call_name(op: u32) -> String {
    match syscall_name(op) {
        "unknown" => format!("{op:#x}"),
        name => name.to_owned(),
    }
}

fn event_line(event: &CaptureRecord, capture: &Capture) -> String {
    let relative_us = capture
        .begin
        .map_or(0, |begin| event.ns.saturating_sub(begin.start_ns) / 1000);
    let op = if matches!(event.kind, 1 | 2) {
        call_name(event.op)
    } else {
        format!("{:#x}", event.op)
    };
    format!(
        "{relative_us:>8} {:<13} {}:{} → {}:{}  id={}/{} op={op} rc={}",
        event_name(event.kind),
        role_name(event.role),
        event.pid,
        role_name(event.peer_role),
        event.peer_pid,
        event.id,
        event.parent,
        event.status
    )
}

type Recording = Result<(TraceSummary, String), String>;

struct Task {
    stop: Arc<AtomicBool>,
    result: JoinHandle<Recording>,
}

impl Drop for TracePane {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.stop.store(true, Ordering::Release);
            let _ = task.result.join();
        }
    }
}

#[cfg(target_os = "ravenbsd")]
fn record(pid: u32, start: u64, duration: u8, follow: bool, stop: &AtomicBool) -> Recording {
    use raven_dtrace_user::{
        Errno,
        capture_args::Selection,
        capture_live::{self, Error},
        capture_sys::CaptureKernel,
    };

    let current = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|line| Process::parse(&line));
    if current.is_none_or(|process| process.key() != (pid, start)) {
        return Err("The selected process is no longer available".to_owned());
    }
    let mut text = String::new();
    capture_live::capture_buffered(
        &mut CaptureKernel,
        &mut text,
        Selection::Pid(u64::from(pid), follow),
        duration,
        || stop.load(Ordering::Acquire),
    )
    .map_err(|error| match error {
        Error::Backend(Errno::EBUSY) => "DTrace is busy with another session".to_owned(),
        Error::Backend(Errno::EPERM | Errno::EACCES) => {
            "Live DTrace capture requires root".to_owned()
        }
        Error::Backend(error) => format!("Capture failed: {}", error.description()),
        other => format!("Capture failed: {other:?}"),
    })?;
    let report = parse(text.as_bytes()).map_err(|error| error.to_string())?;
    Ok((report, text))
}

#[cfg(not(target_os = "ravenbsd"))]
fn record(_pid: u32, _start: u64, _duration: u8, _follow: bool, _stop: &AtomicBool) -> Recording {
    Err("Live capture requires RavenBSD".to_owned())
}

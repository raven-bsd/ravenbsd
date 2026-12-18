// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use raven_dtrace_user::capture_report::{Capture, Health, Transcript};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::Path,
};

pub(crate) struct TraceSummary {
    pub(crate) health: Health,
    pub(crate) rows: Vec<TraceRow>,
}

#[derive(Default)]
pub(crate) struct TraceRow {
    pub(crate) pid: u64,
    pub(crate) syscall: u32,
    pub(crate) completed: u64,
    pub(crate) errors: u64,
    pub(crate) total_ns: u64,
    pub(crate) max_ns: u64,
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
    let mut trace = Transcript::default();
    let mut previous = None;
    for line in BufReader::new(file.take(LIMIT)).split(b'\n') {
        if let Some(capture) = trace.push(&line?) {
            previous = Some(capture);
        }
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
    for event in capture.records {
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
        }
    }
    let mut rows: Vec<_> = groups.into_values().collect();
    rows.sort_by_key(|row| (std::cmp::Reverse(row.max_ns), row.pid, row.syscall));
    TraceSummary {
        health: capture.health,
        rows,
    }
}

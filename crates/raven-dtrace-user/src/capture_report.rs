// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounded offline DTrace transcript assembly.

use alloc::{collections::BTreeMap, vec::Vec};
use raven_dtrace_core::{
    capture::CaptureRecord,
    capture_serial::{Begin, End, Frame, Reason, parse},
};

/// Upper bound for retained events in a single capture.
pub const REPORT_RECORDS: usize = 4096;

/// Integrity of one serial capture, independent of application success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    /// Valid complete stream without loss.
    Clean,
    /// Valid boundaries but missing evidence.
    Lossy,
    /// Malformed input, missing boundary, or inconsistent accounting.
    Incomplete,
}

/// One capture section, with the original counters kept separate from transcript loss.
#[derive(Debug)]
#[allow(missing_docs)]
pub struct Capture {
    pub begin: Option<Begin>,
    pub end: Option<End>,
    pub records: Vec<CaptureRecord>,
    pub health: Health,
    pub sequence_holes: Option<u64>,
    pub accounted_holes: Option<u64>,
    /// Footer's line count minus successfully read lines; does not prove sequence integrity.
    pub missing_in_transcript: Option<u64>,
    pub clipped: u64,
    pub malformed_lines: u64,
}

/// One root's most specific defensible result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Diagnosis {
    /// The origin's result was observed.
    Completed,
    /// The origin returned an error or failed to resolve.
    Failed,
    /// The kernel committed cancellation of the originating request.
    Cancelled,
    /// The origin's process exited without a normal result.
    ProcessExited,
    /// A park with no observed ready or resume before the sealed cutoff.
    ParkObserved(u64),
    /// A successful readiness transition without an observed resume.
    ReadyObserved(u64),
    /// No barrier proving an outstanding wait was captured.
    OpenNoWait,
    /// The available evidence does not justify an outstanding wait age.
    Incomplete,
}

/// Observations supporting the diagnosis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct RootReport {
    pub diagnosis: Diagnosis,
    pub last_boundary: Option<CaptureRecord>,
    pub wait: Option<CaptureRecord>,
    pub terminal: Option<CaptureRecord>,
    pub coverage_incomplete: bool,
}

impl Capture {
    /// Render metadata and conservative diagnoses; root filtering never hides capture loss.
    pub fn render(&self, out: &mut impl core::fmt::Write, root: Option<u64>) -> core::fmt::Result {
        let health = match self.health {
            Health::Clean => "clean",
            Health::Lossy => "lossy",
            Health::Incomplete => "incomplete",
        };
        write!(
            out,
            "capture={} health={health}",
            self.begin.map_or(0, |b| b.generation)
        )?;
        if let Some(end) = self.end {
            writeln!(
                out,
                " cut_ns={} full={} unsupported={} copy={} coverage={} discard={}",
                end.cut_ns, end.full, end.unsupported, end.copy, end.coverage, end.discard
            )?;
        } else {
            writeln!(out, " final accounting unavailable (missing footer)")?;
        }
        writeln!(
            out,
            "transcript_missing={:?} malformed={} clipped={}",
            self.missing_in_transcript, self.malformed_lines, self.clipped
        )?;
        let mut roots = alloc::collections::BTreeSet::new();
        for &r in &self.records {
            if r.root == 0 {
                render_record(out, r)?;
            } else if root.is_none_or(|target| target == r.root) {
                roots.insert(r.root);
            }
        }
        for root in roots {
            let report = self.diagnose(root);
            writeln!(out, "root={root}")?;
            for &r in self.records.iter().filter(|r| r.root == root) {
                render_record(out, r)?;
            }
            match report.diagnosis {
                Diagnosis::Completed => write!(out, "  completed")?,
                Diagnosis::Failed => write!(out, "  failed")?,
                Diagnosis::Cancelled => write!(out, "  cancelled")?,
                Diagnosis::ProcessExited => write!(out, "  process-exited")?,
                Diagnosis::ParkObserved(age) => {
                    write!(out, "  park-observed park_age_at_cut_ns={age}")?
                }
                Diagnosis::ReadyObserved(age) => {
                    write!(out, "  ready-observed ready_age_at_cut_ns={age}")?
                }
                Diagnosis::OpenNoWait => write!(out, "  open-no-wait; wait age unavailable")?,
                Diagnosis::Incomplete => write!(out, "  incomplete; wait age unavailable")?,
            }
            if let Some(terminal) = report.terminal {
                write!(out, " status={}", terminal.status)?;
                if terminal.kind == 14 && terminal.aux == 5 && terminal.status == 0 {
                    write!(out, " (no errno available)")?;
                }
            }
            if report.coverage_incomplete {
                write!(out, "; coverage incomplete")?;
            }
            writeln!(out)?;
            if let Some(last) = report.last_boundary {
                write!(
                    out,
                    "  last boundary: {} id={}",
                    event_name(last.kind),
                    last.id
                )?;
                if last.kind == 4 && matches!(report.diagnosis, Diagnosis::ParkObserved(_)) {
                    write!(out, "; no reply observed before cutoff")?;
                }
                writeln!(out)?;
            }
        }
        Ok(())
    }

    /// Diagnose one root without treating an absent record as a hang.
    #[must_use]
    pub fn diagnose(&self, root: u64) -> RootReport {
        let mut report = RootReport {
            diagnosis: Diagnosis::Incomplete,
            last_boundary: None,
            wait: None,
            terminal: None,
            coverage_incomplete: self.health != Health::Clean,
        };
        let mut nodes = BTreeMap::<NodeKey, Node>::new();
        for &r in self.records.iter().filter(|r| r.root == root && root != 0) {
            report.last_boundary = Some(r);
            let Some(key) = node_key(r) else {
                report.coverage_incomplete = true;
                continue;
            };
            if let Some(node) = nodes.get_mut(&key) {
                report.coverage_incomplete |= !node.observe(r);
            } else {
                nodes.insert(key, Node::new(r));
            }
        }

        let mut origins = nodes
            .iter()
            .filter(|(k, n)| k.kind != 4 && n.first.parent_kind == 0);
        let origin = origins.next();
        if origin.is_none() || origins.next().is_some() {
            report.coverage_incomplete = true;
        }
        let mut best = None::<(usize, u64, CaptureRecord, CaptureRecord)>;
        for (key, node) in &nodes {
            if node.seen & opening_mask(key.kind) == 0 {
                report.coverage_incomplete = true;
            }
            let Some(depth) = path_depth(&nodes, *key) else {
                report.coverage_incomplete = true;
                continue;
            };
            if key.kind != 4 || node.seen & flag(9) == 0 || node.seen & flag(11) != 0 {
                continue;
            }
            if self.exited(node.first).is_some() {
                continue;
            }
            let Some(boundary) = nodes.get(&parent_key(node.first)).map(|n| n.last) else {
                report.coverage_incomplete = true;
                continue;
            };
            if best.is_none_or(|(d, id, _, _)| depth > d || (depth == d && key.id < id)) {
                best = Some((depth, key.id, node.last, boundary));
            }
        }
        if let Some((_, _, wait, boundary)) = best {
            report.wait = Some(wait);
            report.last_boundary = Some(boundary);
        }
        if let Some((_, node)) = origin {
            if let Some(terminal) = node.terminal {
                report.terminal = Some(terminal);
                report.wait = None;
                report.last_boundary = Some(terminal);
                report.diagnosis = match terminal.kind {
                    7 => Diagnosis::Cancelled,
                    8 => Diagnosis::Failed,
                    14 if terminal.aux == 5 => Diagnosis::Failed,
                    _ if terminal.status != 0 => Diagnosis::Failed,
                    _ => Diagnosis::Completed,
                };
                return report;
            }
            if let Some(exit) = self.exited(node.first) {
                report.terminal = Some(exit);
                report.wait = None;
                report.last_boundary = Some(exit);
                report.diagnosis = Diagnosis::ProcessExited;
                return report;
            }
        }
        if !report.coverage_incomplete {
            report.diagnosis = match (report.wait, self.end) {
                (Some(wait), Some(end)) => match end.cut_ns.checked_sub(wait.ns) {
                    Some(age) if wait.kind == 10 => Diagnosis::ReadyObserved(age),
                    Some(age) => Diagnosis::ParkObserved(age),
                    None => Diagnosis::Incomplete,
                },
                (None, _) => Diagnosis::OpenNoWait,
                _ => Diagnosis::Incomplete,
            };
        }
        report
    }

    fn exited(&self, event: CaptureRecord) -> Option<CaptureRecord> {
        self.records
            .iter()
            .copied()
            .find(|r| r.kind == 15 && r.pid == event.pid && r.seq > event.seq)
    }
}

/// Display name of a capture participant role.
pub fn role_name(role: u8) -> &'static str {
    match role {
        1 => "file",
        2 => "ufs",
        3 => "block",
        4 => "disk",
        5 => "initfs",
        _ => "other",
    }
}

/// Display name of a capture record kind.
pub fn event_name(kind: u16) -> &'static str {
    match kind {
        1 => "syscall:entry",
        2 => "syscall:return",
        3 => "ipc:queue",
        4 => "ipc:receive",
        5 => "ipc:handler",
        6 => "ipc:complete",
        7 => "ipc:cancel",
        8 => "ipc:reject",
        9 => "wait:park",
        10 => "wait:ready",
        11 => "wait:resume",
        12 => "pager:begin",
        13 => "pager:branch",
        14 => "pager:end",
        15 => "process:exit",
        16 => "boot:armed",
        17 => "scheme:register",
        18 => "block:start",
        19 => "block:end",
        _ => "unsupported",
    }
}

fn render_record(out: &mut impl core::fmt::Write, r: CaptureRecord) -> core::fmt::Result {
    write!(
        out,
        "  seq={} ns={} {} {} pid={} tid={} id={} parent={}:{} op={} status={}",
        r.seq,
        r.ns,
        event_name(r.kind),
        role_name(r.role),
        r.pid,
        r.tid,
        r.id,
        r.parent_kind,
        r.parent,
        r.op,
        r.status
    )?;
    if r.peer_pid != 0 {
        write!(
            out,
            " peer={} pid={} tid={}",
            role_name(r.peer_role),
            r.peer_pid,
            r.peer_tid
        )?;
    }
    if r.aux != 0 {
        write!(out, " aux={}", r.aux)?;
    }
    writeln!(out)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct NodeKey {
    kind: u8,
    id: u64,
}

fn node_key(r: CaptureRecord) -> Option<NodeKey> {
    let kind = match r.kind {
        1 | 2 => 1,
        3..=8 | 18 | 19 => 2,
        12..=14 => 3,
        9..=11 => 4,
        _ => return None,
    };
    Some(NodeKey { kind, id: r.id })
}

fn parent_key(r: CaptureRecord) -> NodeKey {
    NodeKey {
        kind: r.parent_kind,
        id: r.parent,
    }
}

fn path_depth(nodes: &BTreeMap<NodeKey, Node>, mut key: NodeKey) -> Option<usize> {
    let mut child = nodes.get(&key)?.first;
    for depth in 0..nodes.len() {
        if child.parent_kind == 0 {
            return Some(depth);
        }
        let parent = parent_key(child);
        let next = nodes.get(&parent)?.first;
        if next.seq >= child.seq || next.ns > child.ns || parent == key {
            return None;
        }
        key = parent;
        child = next;
    }
    None
}

const fn flag(kind: u16) -> u32 {
    1u32 << kind
}

const fn opening_mask(kind: u8) -> u32 {
    match kind {
        1 => flag(1),
        2 => flag(3) | flag(8),
        3 => flag(12),
        4 => flag(9),
        _ => 0,
    }
}

struct Node {
    first: CaptureRecord,
    last: CaptureRecord,
    terminal: Option<CaptureRecord>,
    seen: u32,
}

fn terminal(r: CaptureRecord) -> Option<CaptureRecord> {
    matches!(r.kind, 2 | 6..=8 | 14).then_some(r)
}

impl Node {
    fn new(r: CaptureRecord) -> Self {
        Self {
            first: r,
            last: r,
            terminal: terminal(r),
            seen: flag(r.kind),
        }
    }

    fn observe(&mut self, r: CaptureRecord) -> bool {
        let bit = flag(r.kind);
        let paired = r.pid == self.first.pid
            && r.tid == self.first.tid
            && r.peer_pid == self.first.peer_pid
            && parent_key(r) == parent_key(self.first)
            && r.detail == self.first.detail
            && (matches!(r.kind, 18 | 19) || r.op == self.first.op)
            && r.seq > self.last.seq
            && r.ns >= self.last.ns;
        if !paired || (self.seen & bit != 0 && r.kind != 5) {
            return false;
        }
        if let Some(end) = terminal(r) {
            if self.terminal.is_some() {
                return false;
            }
            self.terminal = Some(end);
        }
        let matched = match r.kind {
            9 => self.seen == 0,
            10 => self.seen == flag(9),
            11 => self.seen & flag(9) != 0,
            _ => true,
        };
        self.last = r;
        self.seen |= bit;
        matched
    }
}

/// Incrementally assemble separate sections from complete console lines.
#[derive(Default)]
pub struct Transcript {
    pending: Option<Section>,
}

#[derive(Default)]
struct Section {
    generation: Option<u64>,
    begin: Option<Begin>,
    end: Option<End>,
    records: Vec<CaptureRecord>,
    received: u64,
    clipped: u64,
    malformed: u64,
}

impl Transcript {
    /// Consume a line, returning the previous section if a new header closes it.
    pub fn push(&mut self, line: &[u8]) -> Option<Capture> {
        let frame = match parse(line) {
            Ok(Some(frame)) => frame,
            Ok(None) => return None,
            Err(_) => {
                self.pending
                    .get_or_insert_with(Section::default)
                    .note_malformed();
                return None;
            }
        };
        if let Frame::Begin(begin) = frame {
            return self
                .pending
                .replace(Section {
                    generation: Some(begin.generation),
                    begin: Some(begin),
                    ..Section::default()
                })
                .map(Section::close);
        }
        let current = self.pending.get_or_insert_with(Section::default);
        let generation = match frame {
            Frame::Begin(_) => return None,
            Frame::Event(generation, _) => generation,
            Frame::End(end) => end.generation,
        };
        let expected = *current.generation.get_or_insert(generation);
        if expected != generation || current.end.is_some() {
            current.note_malformed();
            return None;
        }
        match frame {
            Frame::Event(_, record) => {
                current.received = current.received.saturating_add(1);
                if current.records.len() < REPORT_RECORDS {
                    current.records.push(record);
                } else {
                    current.clipped = current.clipped.saturating_add(1);
                }
            }
            Frame::End(end) => current.end = Some(end),
            Frame::Begin(_) => {}
        }
        None
    }

    /// Close the last section at EOF.
    pub fn finish(self) -> Option<Capture> {
        self.pending.map(Section::close)
    }
}

impl Section {
    fn note_malformed(&mut self) {
        self.malformed = self.malformed.saturating_add(1);
    }

    fn close(mut self) -> Capture {
        self.records.sort_unstable_by_key(|r| r.seq);
        let duplicate = self.records.windows(2).any(|p| p[0].seq == p[1].seq);
        let accounted_holes = self.end.and_then(End::accounted_holes);
        let missing_in_transcript = self
            .end
            .and_then(|end| end.emitted.checked_sub(self.received));
        let mut sequence_holes = None;
        let mut health = Health::Incomplete;
        if let (Some(begin), Some(end)) = (self.begin, self.end) {
            let interval_valid = (begin.start_ns..=begin.deadline_ns).contains(&end.cut_ns)
                && match end.reason {
                    Reason::Deadline => end.cut_ns == begin.deadline_ns,
                    Reason::Stop => end.cut_ns < begin.deadline_ns,
                    Reason::Budget => true,
                };
            let fields_valid = self.records.iter().all(|r| {
                (1..=end.attempts).contains(&r.seq) && (begin.start_ns..=end.cut_ns).contains(&r.ns)
            });
            if fields_valid && !duplicate && self.clipped == 0 {
                sequence_holes = end.attempts.checked_sub(self.received);
            }
            if interval_valid
                && fields_valid
                && self.malformed == 0
                && !duplicate
                && self.clipped == 0
                && let (Some(holes), Some(accounted), Some(missing)) =
                    (sequence_holes, accounted_holes, missing_in_transcript)
                && accounted.checked_add(missing) == Some(holes)
            {
                health = if holes == 0 && end.coverage == 0 {
                    Health::Clean
                } else {
                    Health::Lossy
                };
            }
        }
        Capture {
            begin: self.begin,
            end: self.end,
            records: self.records,
            health,
            sequence_holes,
            accounted_holes,
            missing_in_transcript,
            clipped: self.clipped,
            malformed_lines: self.malformed,
        }
    }
}

#[cfg(test)]
#[path = "capture_report_ut.rs"]
mod tests;

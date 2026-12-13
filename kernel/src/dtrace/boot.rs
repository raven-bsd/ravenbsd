// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Opt-in kernel serial consumer. Normal boot creates no task or buffer.

use super::{
    capture,
    model::{
        capture::{CaptureInfo, CaptureRecord},
        capture_boot::{BootCapture, parse},
        capture_serial::{Begin, End, Frame, Mode, Reason, encode_console as encode},
        capture_session::{Owner, Target},
    },
};
use core::sync::atomic::{AtomicBool, Ordering};

static HEADER_READY: AtomicBool = AtomicBool::new(false);

fn output(frame: Frame) -> bool {
    let Some(line) = encode(frame) else {
        return false;
    };
    crate::log::write_bytes(line.as_bytes());
    true
}

pub(crate) fn start() {
    let seconds = match parse(crate::memory::paging::cmdline()) {
        BootCapture::Off => return,
        BootCapture::Invalid => {
            crate::kprintln!("dtrace: invalid or duplicate boot setting; capture disabled");
            return;
        }
        BootCapture::Storage(seconds) => seconds,
    };
    let id = match capture::begin(Owner::Kernel, Target::Boot, u64::from(seconds) * 1000) {
        Ok(id) => id,
        Err(error) => {
            crate::kprintln!("dtrace: boot capture failed: {error:?}");
            return;
        }
    };
    HEADER_READY.store(false, Ordering::Release);
    if let Err(error) = crate::sched::spawn_kernel("dtrace-boot", collect) {
        let _ = capture::end(id);
        crate::kprintln!("dtrace: boot consumer failed: {error:?}");
        return;
    }
    let Ok(info) = capture::info(id) else {
        let _ = capture::end(id);
        return;
    };
    if !output(Frame::Begin(Begin {
        generation: id,
        mode: Mode::Boot,
        target: 0,
        flags: 0,
        start_ns: info.start_ns,
        deadline_ns: info.deadline_ns,
    })) {
        let _ = capture::end(id);
        return;
    }
    capture::emit(
        id,
        CaptureRecord {
            kind: 16,
            ..CaptureRecord::EMPTY
        },
    );
    HEADER_READY.store(true, Ordering::Release);
}

fn collect() {
    while !HEADER_READY.load(Ordering::Acquire) {
        if !capture::enabled() {
            return;
        }
        crate::sched::sleep::sleep_ns(100_000_000);
    }
    let id = capture::generation();
    let result = collect_inner(id);
    let _ = capture::end(id);
    if !result {
        crate::kprintln!("dtrace: boot capture incomplete");
    }
}

fn collect_inner(id: u64) -> bool {
    let Ok(info) = capture::info(id) else {
        return false;
    };
    let Some(final_deadline) = info.deadline_ns.checked_add(5_000_000_000) else {
        return false;
    };
    let mut records = alloc::vec::Vec::new();
    if records.try_reserve_exact(4).is_err() {
        return false;
    }
    let mut sealed = false;
    let mut emitted = 0u64;
    loop {
        let now = crate::time::now_ns();
        if !sealed && now >= info.deadline_ns {
            if capture::seal(id).is_err() {
                return false;
            }
            sealed = true;
        }
        if now >= final_deadline {
            break;
        }
        records.clear();
        if capture::read(id, 4, &mut records).is_err() {
            return false;
        }
        capture::finish_read(id, 0);
        for &record in &records {
            if !output(Frame::Event(id, record)) {
                return false;
            }
            emitted = emitted.saturating_add(1);
        }
        if sealed && records.is_empty() {
            break;
        }
        let limit = if sealed {
            final_deadline
        } else {
            info.deadline_ns
        };
        let sleep = limit.saturating_sub(crate::time::now_ns()).min(100_000_000);
        if sleep != 0 {
            crate::sched::sleep::sleep_ns(sleep);
        }
    }
    let Ok(info) = capture::info(id) else {
        return false;
    };
    footer(info, emitted)
}

fn footer(info: CaptureInfo, emitted: u64) -> bool {
    output(Frame::End(End {
        generation: info.generation,
        cut_ns: info.cut_ns,
        attempts: info.attempts,
        emitted,
        full: info.cpus.iter().map(|cpu| cpu.dropped_full).sum(),
        unsupported: info.unsupported_cpu,
        copy: info.copy_lost,
        coverage: info.coverage_miss,
        discard: info.pending,
        reason: if info.pending != 0 {
            Reason::Budget
        } else {
            Reason::Deadline
        },
    }))
}

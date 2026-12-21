// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Resource observations for the same-PID UFS comparison.

use core::sync::atomic::{AtomicU8, Ordering};

use raven_elf::Elf;

use super::Process;

pub(crate) fn enabled() -> bool {
    static ENABLED: AtomicU8 = AtomicU8::new(0);
    match ENABLED.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::process::cmdline_has("e06-resources");
            ENABLED.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

pub(super) fn load(pid: u64, mode: &str, elf: &Elf<'_>, image_bytes: u64) {
    for (index, segment) in elf.segments().enumerate() {
        crate::log::marker_line(format_args!(
            "e06-segment: pid={pid} mode={mode} index={index} image_bytes={image_bytes} offset={} vaddr={} filesz={} memsz={} prot={}",
            segment.offset, segment.vaddr, segment.filesz, segment.memsz, segment.prot
        ));
    }
}

/// Count owners at a probe barrier. These system-wide values are a point sample;
/// independent service activity can change them between observations.
pub(crate) fn sample(target: &Process) {
    let handles = target.handles.lock().len();
    let [clients, active, queued, ..] = crate::process::request_holder_stats();
    let captures = crate::ipc::capture::slot_stats();
    let (closes, _, _) = crate::ipc::router::close_notice_stats();
    let donations = crate::sync::donation_calls();
    let grants = crate::syscall::file_backing::audit_live_grants();
    let backings = crate::syscall::file_backing::audit_live_backings();
    crate::log::marker_line(format_args!(
        "e06-owners: pid={} handles={handles} grants={grants} backings={backings} clients={clients} active={active} queued={queued} closes={closes} donations={donations} captures={} pages={}",
        target.id, captures.active, captures.pages
    ));
}

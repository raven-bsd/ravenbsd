// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Target glue: initfs, manifests, spawning, waves and the process-wide core.

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::clock;
use raven_abi::types::{Handle, Rights};
use raven_initfs::{Initfs, MetadataEntry};
use raven_proto_fs::{O_CREAT, O_RDWR, O_TRUNC, O_WRONLY, OpenFlags};
use raven_proto_svc::State;
use raven_rt::spawn::{HandleTransfer, RtSys, SpawnAttributes, SpawnError, SpawnOptions, Sys};
use raven_rt::sync::Mutex;
use raven_rt::sys::with_initfs_entry;
use raven_scheme::Server;
use raven_svc_manifest::{
    GraphError, Manifest, Overrides, ParseError, ParseErrorKind, UnknownService, apply_overrides,
    parse_overrides,
};

use crate::boot_order::boot_order;
use crate::config::{self, Config};
use crate::health::Health;
use crate::state::{MergeError, Notice, StartRequest, Supervisor};

/// Only the verified initfs header and file table remain mapped between launches.
static INITFS: Mutex<Option<Initfs<'static>>> = Mutex::new(None);
/// The process-wide supervisor state.
static CORE: Mutex<Option<Arc<Mutex<Core>>>> = Mutex::new(None);
/// The registered `svc:` server, moved into its thread.
static SERVER: Mutex<Option<Server>> = Mutex::new(None);
/// Fallback clock counter when `CLOCK_MONOTONIC` is unavailable.
static FALLBACK_MS: AtomicU64 = AtomicU64::new(0);
/// True after a successful root pivot: merged root services execute from `/`, not `/root`.
static ROOT_PIVOTED: AtomicBool = AtomicBool::new(false);
/// True once getty has been released: optional service lines must not follow the prompt.
static CONSOLE_QUIET: AtomicBool = AtomicBool::new(false);
/// Incremented when a worker or a control request changes the supervisor's work.
static SUPERVISOR_WAKE: AtomicU32 = AtomicU32::new(0);

#[cfg(test)]
#[path = "boot_runtime_ut.rs"]
mod tests;
/// Priority for work started after the boot closure.
///
/// The console session runs at the default priority; the optional daemons start at this lower
/// one so their startup cannot starve the interactive path on a single vCPU. This is the
/// scheduling side of the NetBSD rc.d `LOGIN` ordering: services that run after the console is
/// up are background work.
const BACKGROUND_NICE: i32 = 10;

/// Console-session milestone written by getty (`raven_getty::CONSOLE_READY_PATH`).
const CONSOLE_READY_PATH: &str = "/tmp/console-session-ready";
/// A username or autologin has started authentication in getty.
const LOGIN_STARTED_PATH: &str = "/tmp/console-login-started";
/// Allow an immediate login to claim priority before accessing the root disk.
const LOGIN_GRACE_MS: u64 = 1_000;
/// Upper bound for the console-session wait before the background services start anyway.
///
/// A boot that nobody logs into must still bring the network up, so the wait is bounded and is
/// not a readiness bypass; it only lets an actual login shell finish its startup first.
const CONSOLE_READY_TIMEOUT_MS: u64 = 5_000;

/// Stack for the PID 1 orphan reaper thread.
const REAPER_STACK: usize = 16 * 1024;
/// Retry delay when init has no children or the wait cannot make progress.
const REAPER_RETRY_NS: u64 = 50_000_000;
/// POSIX `P_ALL` from `<sys/wait.h>`; the kernel value is `process::status::P_ALL`.
const WAIT_ANY: u32 = 7;
/// A worker's kernel exit can follow its last notification; reap it within this interval.
const SUPERVISOR_REAP_NS: u64 = 250_000_000;

pub(crate) fn wake_supervisor() {
    SUPERVISOR_WAKE.fetch_add(1, Ordering::Release);
    let _ = raven_rt::futex_wake(&SUPERVISOR_WAKE, 1);
}

/// Reap every exited direct child, including the session children reparented to PID 1.
///
/// FreeBSD `sys/kern/kern_exit.c` `exit1` reparents a dying process's children to `initproc`,
/// and PID 1 is the reaper of last resort (FreeBSD `sbin/init/init.c`, NetBSD `sbin/init`).
/// The per-service workers wait on their own process handle; `process::reap_pid` only removes
/// the exited child from the pid registry, so the handle wait still reads its exit code from
/// the process record. `wait_ex` with no options blocks until a child exits and is woken by
/// the same child-exit notification as the handle wait.
fn reap_orphans(_argument: usize) {
    loop {
        match raven_rt::spawn::wait_ex(WAIT_ANY, 0, 0) {
            Ok((pid, _status)) if pid > 0 => continue,
            Err(Errno::EINTR) => continue,
            _ => {}
        }
        let _ = raven_rt::nanosleep(REAPER_RETRY_NS);
    }
}

/// Whether svcd may still write service lifecycle lines to the console.
#[must_use]
pub(crate) fn console_quiet() -> bool {
    CONSOLE_QUIET.load(Ordering::Acquire)
}

/// State shared by the boot thread, workers and the `svc:` server.
pub(crate) struct Core {
    pub(crate) supervisor: Supervisor,
    pub(crate) config: Config,
    pub(crate) exit_code: Option<i32>,
    pub(crate) pending_starts: Vec<StartRequest>,
    pub(crate) pending_terminations: Vec<Handle>,
    /// Keep worker stacks owned until the kernel has finished their thread exits.
    worker_threads: Vec<raven_rt::thread::Thread>,
    pub(crate) all_up_printed: bool,
    /// The health record read from the UFS root, when the image carries one.
    pub(crate) health: Option<Health>,
    /// True once the marker write has been attempted for this boot.
    pub(crate) health_written: bool,
    /// True when the service was declared by the root filesystem and should run from `/root`.
    pub(crate) root_exec: Vec<bool>,
}

/// Keep only owned parser results after the temporary mapping is removed.
/// Invalid text is a configuration error; a failed mapping is an OS error.
fn parse_entry<T>(
    entry: MetadataEntry<'_>,
    parse: impl FnOnce(&str) -> Result<T, ParseError>,
) -> Result<Result<T, String>, Errno> {
    with_initfs_entry(entry, |data| {
        let text = core::str::from_utf8(data).map_err(|_| "not UTF-8".to_string())?;
        parse(text).map_err(|error| describe_parse_error(&error))
    })
}

/// Map the initfs metadata, parse manifests and run the service manager.
pub fn run() -> i32 {
    let initfs = match raven_rt::sys::map_initfs_metadata() {
        Ok(initfs) => initfs,
        Err(error) => {
            raven_rt::console_println!("svcd: initfs: {}", error.description());
            return 1;
        }
    };
    if INITFS.lock().is_some() {
        raven_rt::console_println!("svcd: initfs: already mapped");
        return 1;
    }
    *INITFS.lock() = Some(initfs);

    let mut manifest_files = 0usize;
    let mut services = Vec::new();
    for entry in initfs.entries_metadata() {
        if !is_manifest_path(entry.path) {
            continue;
        }
        manifest_files += 1;
        match parse_entry(entry, Manifest::parse) {
            Ok(Ok(manifest)) => services.push(manifest),
            Ok(Err(error)) => {
                raven_rt::console_println!("svcd: {}: {}", display_path(entry.path), error);
            }
            Err(error) => {
                raven_rt::console_println!(
                    "svcd: {}: {}",
                    display_path(entry.path),
                    error.description()
                );
                return 1;
            }
        }
    }
    if manifest_files == 0 {
        return crate::legacy::run();
    }
    if services.is_empty() {
        raven_rt::console_println!("svcd: no valid service manifests");
        return 1;
    }

    if let Some(entry) = initfs.find_metadata("/etc/rc.conf") {
        let overrides = match parse_entry(entry, parse_overrides) {
            Ok(Ok(overrides)) => overrides,
            Ok(Err(error)) => {
                raven_rt::console_println!("svcd: /etc/rc.conf: {}", error);
                return 1;
            }
            Err(error) => {
                raven_rt::console_println!("svcd: /etc/rc.conf: {}", error.description());
                return 1;
            }
        };
        if let Err(UnknownService { service }) = apply_overrides(&mut services, &overrides) {
            raven_rt::console_println!("svcd: /etc/rc.conf: unknown service {}", service);
            return 1;
        }
    }

    let config = read_config(&initfs);
    let supervisor = match Supervisor::new(services) {
        Ok(supervisor) => supervisor,
        Err(error) => {
            raven_rt::console_println!("svcd: {}", describe_graph_error(&error));
            return 1;
        }
    };
    // A root-capable image has the blockd -> fsd-ufs -> vfsd chain in its initfs. Other profiles
    // keep the one-phase initfs plan unchanged.
    let root_capable = ["blockd", "fsd-ufs", "vfsd"].iter().all(|name| {
        supervisor
            .services()
            .iter()
            .any(|service| service.name == *name)
    });
    let root_exec = alloc::vec![false; supervisor.len()];
    let core = Arc::new(Mutex::new(Core {
        supervisor,
        config,
        exit_code: None,
        pending_starts: Vec::new(),
        pending_terminations: Vec::new(),
        worker_threads: Vec::new(),
        all_up_printed: false,
        health: None,
        health_written: false,
        root_exec,
    }));
    if CORE.lock().is_some() {
        raven_rt::console_println!("svcd: core already initialised");
        return 1;
    }
    *CORE.lock() = Some(Arc::clone(&core));

    match Server::register("svc") {
        Ok(server) => {
            *SERVER.lock() = Some(server);
        }
        Err(error) => {
            raven_rt::console_println!("svcd: svc: {}", error.description());
            return 1;
        }
    }
    match raven_rt::thread::spawn(crate::svc::thread, 0, 96 * 1024) {
        Ok(_thread) => {}
        Err(_) => {
            raven_rt::console_println!("svcd: svc: cannot create the server thread");
            return 1;
        }
    }
    match raven_rt::thread::spawn(reap_orphans, 0, REAPER_STACK) {
        Ok(_thread) => {}
        Err(_) => {
            raven_rt::console_println!("svcd: reaper: cannot create the thread");
        }
    }

    core.lock().health = read_initfs_health(&initfs);
    if root_capable {
        let selected = bootstrap_selection(core.lock().supervisor.services(), pivot_requested());
        {
            let guard = core.lock();
            if guard.config.boot_trace {
                raven_rt::console_println!(
                    "svcd: bootstrap plan: {}",
                    plan_text(&guard.supervisor, Some(&selected))
                );
            }
        }
        if let Some(code) = run_waves(&core, Some(&selected), false, false, None) {
            return code;
        }
        if pivot_requested() {
            match activate_pivot_root(&core) {
                Ok(()) => {
                    core.lock().health = read_health_at("");
                }
                Err(reason) => {
                    raven_rt::console_println!("svcd: root pivot: {reason}; staying on the initfs");
                }
            }
        } else {
            match activate_root(&core) {
                Ok(()) => {
                    core.lock().health = read_health_at("/root");
                }
                Err(reason) => {
                    raven_rt::console_println!("svcd: root: {reason}; starting the initfs plan");
                }
            }
        }
        // Isolate root one-shots. Independent providers in the getty closure
        // may overlap once the bootstrap dependencies are already running.
        if let Some(code) = run_full_plan(&core, true, true) {
            return code;
        }
    } else if let Some(code) = run_full_plan(&core, false, false) {
        return code;
    }

    core.lock().supervisor.set_boot_complete();
    loop {
        let observed = SUPERVISOR_WAKE.load(Ordering::Acquire);
        pump(&core);
        if let Some(code) = core.lock().exit_code {
            return code;
        }
        let (all_up_first, health_due, settled, settled_code, exit_when_settled) = {
            let mut guard = core.lock();
            let all_up = guard.supervisor.all_up();
            let first = all_up && !guard.all_up_printed;
            if first {
                guard.all_up_printed = true;
            }
            let health_due =
                !guard.health_written && guard.health.is_some() && guard.supervisor.health_ready();
            if health_due {
                guard.health_written = true;
            }
            let settled = guard.supervisor.settled();
            (
                first,
                health_due,
                settled,
                guard.supervisor.settled_exit_code(),
                guard.config.exit_when_settled,
            )
        };
        if all_up_first {
            raven_rt::console_println!("svcd: all services up");
        }
        if health_due {
            raven_rt::console_println!("svcd: required services ready");
            if let Some(health) = core.lock().health {
                match crate::health::mark(health) {
                    Ok(()) => {
                        raven_rt::console_println!("svcd: health marker written");
                    }
                    Err(error) => raven_rt::console_eprintln!("svcd: health marker: {error}"),
                }
            }
        }
        if exit_when_settled && settled {
            raven_rt::console_println!("svcd: settled");
            return settled_code;
        }
        let _ = raven_rt::futex_wait(&SUPERVISOR_WAKE, observed, Some(SUPERVISOR_REAP_NS));
    }
}

/// Start the current plan, optionally restricted to a bootstrap selection and to services that
/// have not been started yet. Returns an exit code when a service asked svcd to exit.
fn run_waves(
    core: &Arc<Mutex<Core>>,
    selected: Option<&[bool]>,
    only_unstarted: bool,
    serial: bool,
    critical: Option<&[bool]>,
) -> Option<i32> {
    let waves = { core.lock().supervisor.plan().waves.clone() };
    for wave in waves {
        let members: Vec<usize> = {
            let guard = core.lock();
            wave.iter()
                .copied()
                .filter(|index| {
                    selected.is_none_or(|selected| selected.get(*index).copied().unwrap_or(false))
                        && (!only_unstarted
                            || !guard
                                .supervisor
                                .runtime()
                                .get(*index)
                                .is_some_and(|runtime| runtime.started))
                })
                .collect()
        };
        if members.is_empty() {
            continue;
        }
        if serial {
            for index in members {
                if let Some(code) = start_and_wait(core, &[index], critical) {
                    return Some(code);
                }
            }
        } else if let Some(code) = start_and_wait(core, &members, critical) {
            return Some(code);
        }
    }
    None
}

/// Start `members` and wait for the boot-critical ones to become ready or terminal.
///
/// Services outside the getty dependency closure keep running on their own workers: the login
/// must not wait for a network service that cannot start on a board without a NIC. The boot
/// report later marks a still-starting non-critical service unavailable.
fn start_and_wait(
    core: &Arc<Mutex<Core>>,
    members: &[usize],
    critical: Option<&[bool]>,
) -> Option<i32> {
    for &index in members {
        let generation = { core.lock().supervisor.start(index, now_ms()) };
        if let Some(generation) = generation {
            spawn_worker(core, index, generation);
        }
    }
    loop {
        let observed = SUPERVISOR_WAKE.load(Ordering::Acquire);
        pump(core);
        if let Some(code) = core.lock().exit_code {
            return Some(code);
        }
        let done = {
            let guard = core.lock();
            members.iter().all(|&index| {
                if critical.is_some_and(|mask| !mask.get(index).copied().unwrap_or(false)) {
                    return true;
                }
                guard.supervisor.runtime().get(index).is_none_or(|runtime| {
                    runtime.ever_ready
                        || matches!(
                            runtime.state,
                            State::Failed | State::GaveUp | State::Stopped
                        )
                })
            })
        };
        if done {
            return None;
        }
        let _ = raven_rt::futex_wait(&SUPERVISOR_WAKE, observed, Some(SUPERVISOR_REAP_NS));
    }
}

/// Give an immediate login first use of the root disk. With no console
/// user, one sleep and one lookup suffice. An active login retains the
/// original deadline and the prompt milestone, even on a single vCPU.
fn wait_for_console_ready() {
    let start = now_ms();
    let grace = start.saturating_add(LOGIN_GRACE_MS);
    let deadline = start.saturating_add(CONSOLE_READY_TIMEOUT_MS);
    loop {
        let remaining = grace.saturating_sub(now_ms());
        if remaining == 0 {
            break;
        }
        let _ = raven_rt::nanosleep(remaining * 1_000_000);
    }
    if matches!(raven_rt::fs::stat(LOGIN_STARTED_PATH), Err(Errno::ENOENT)) {
        return;
    }
    while now_ms() < deadline {
        if raven_rt::fs::stat(CONSOLE_READY_PATH).is_ok() {
            return;
        }
        let _ = raven_rt::nanosleep(50_000_000);
    }
}

/// Start the optional services after the console handoff.
///
/// Running the optional wave preserves manifest order: ssh-chmod and
/// ssh-hostkeys reach their dependencies before sshd, and sshd only starts once
/// the host key exists. Console output stays suppressed by [`console_quiet`].
fn start_optional(core: &Arc<Mutex<Core>>, optional: &[usize], only_unstarted: bool) {
    let (prerequisites, rest) = {
        let guard = core.lock();
        let services = guard.supervisor.services();
        let mut prerequisites = alloc::vec![false; services.len()];
        for index in optional.iter().copied() {
            let Some(service) = services.get(index) else {
                continue;
            };
            for need in &service.needs {
                let provider = if need.starts_with("scheme:") {
                    services.iter().position(|candidate| {
                        candidate.enable
                            && candidate
                                .provides
                                .iter()
                                .any(|provide| provide.as_str() == need.as_str())
                    })
                } else {
                    services
                        .iter()
                        .position(|candidate| candidate.enable && candidate.name == *need)
                };
                if let Some(provider) = provider
                    && optional.contains(&provider)
                    && let Some(slot) = prerequisites.get_mut(provider)
                {
                    *slot = true;
                }
            }
        }
        let rest: Vec<usize> = optional
            .iter()
            .copied()
            .filter(|index| !prerequisites.get(*index).copied().unwrap_or(false))
            .collect();
        (prerequisites, rest)
    };
    // The prompt is already on the console; waiting for the optional prerequisites cannot
    // affect the boot budget, but it keeps ssh-chmod/ssh-hostkeys ahead of sshd.
    let _ = run_waves(
        core,
        Some(prerequisites.as_slice()),
        only_unstarted,
        false,
        Some(prerequisites.as_slice()),
    );
    if !rest.is_empty() {
        let mut mask = {
            let guard = core.lock();
            alloc::vec![false; guard.supervisor.len()]
        };
        for index in rest {
            if let Some(slot) = mask.get_mut(index) {
                *slot = true;
            }
        }
        let no_critical = alloc::vec![false; mask.len()];
        let _ = run_waves(
            core,
            Some(mask.as_slice()),
            only_unstarted,
            false,
            Some(no_critical.as_slice()),
        );
    }
}

/// The getty banner/login is the user-visible last line; printing the concise boot report before
/// it keeps later service lines from scrolling the prompt away. A getty failure still prints and
/// still fails the boot.
fn run_full_plan(core: &Arc<Mutex<Core>>, only_unstarted: bool, serial: bool) -> Option<i32> {
    let (getty, closure, optional) = {
        let guard = core.lock();
        let getty = guard
            .supervisor
            .services()
            .iter()
            .position(|service| service.name == "getty" && service.enable);
        match getty {
            Some(index) => {
                let (closure, optional) = boot_order(guard.supervisor.services(), index);
                (Some(index), closure, optional)
            }
            None => (None, Vec::new(), Vec::new()),
        }
    };
    let selected = getty.map(|getty| {
        let mut mask = alloc::vec![false; core.lock().supervisor.len()];
        for (index, member) in closure.iter().copied().enumerate() {
            if member
                && index != getty
                && let Some(slot) = mask.get_mut(index)
            {
                *slot = true;
            }
        }
        mask
    });
    if let Some(mask) = selected.as_deref().filter(|_| serial && only_unstarted) {
        // On one CPU concurrent starts just contend for the executable reader.
        // Use the original serial order if no CPU samples are available.
        let mut rows =
            [raven_abi::observe::CpuStats::default(); crate::boot_order::MAX_ROOT_STARTS];
        let cpus = raven_rt::observe::cpus_into(&mut rows).map_or(1, |r| r.len());
        let mut starts = {
            let guard = core.lock();
            let supervisor = &guard.supervisor;
            crate::boot_order::RootStarts::new(&supervisor.plan().waves, cpus, |i| {
                mask[i] && !supervisor.runtime()[i].started
            })
        };
        loop {
            let observed = SUPERVISOR_WAKE.load(Ordering::Acquire);
            pump(core);
            let mut guard = core.lock();
            if let Some(code) = guard.exit_code {
                return Some(code);
            }
            let supervisor = &mut guard.supervisor;
            if let Some(index) = starts.next(supervisor.services(), |i| {
                let runtime = &supervisor.runtime()[i];
                runtime.ever_ready
                    || matches!(
                        runtime.state,
                        State::Failed | State::GaveUp | State::Stopped
                    )
            }) {
                let generation = supervisor.start(index, now_ms())?;
                drop(guard);
                spawn_worker(core, index, generation);
            } else if starts.done() {
                break;
            } else {
                drop(guard);
                let _ = raven_rt::futex_wait(&SUPERVISOR_WAKE, observed, Some(SUPERVISOR_REAP_NS));
            }
        }
    } else if let Some(code) = run_waves(
        core,
        selected.as_deref(),
        only_unstarted,
        serial,
        selected.as_deref(),
    ) {
        return Some(code);
    }
    if let Some(index) = getty {
        print_boot_report(core, index);
        // Keep the lifecycle line the release cases anchor, but print it before the banner so the
        // prompt remains the final console line.
        raven_rt::console_println!("svcd: getty up");
        // The kernel serializes this handoff with every diagnostic producer. It must
        // succeed before getty can print a prompt.
        if let Err(error) = raven_rt::sys::log_finish_boot() {
            raven_rt::console_eprintln!("svcd: console handoff: {}", error.description());
            return Some(1);
        }
        let welcome = alloc::format!("\nWelcome to RavenBSD 0.1 {}\n", boot_arch());
        let _ = raven_rt::debug_write(welcome.as_bytes());
        core.lock().all_up_printed = true;
        let generation = { core.lock().supervisor.start(index, now_ms()) };
        if let Some(generation) = generation {
            spawn_worker(core, index, generation);
        }
        // R08: getty owns the console from here. Optional workers start silently; their
        // lifecycle and timing rows must not follow the login prompt.
        CONSOLE_QUIET.store(true, Ordering::Release);
        // Protect an immediate login's profile reads from background I/O.
        wait_for_console_ready();
        // Everything started after the boot closure is background work. NetBSD rc.d orders
        // services that REQUIRE `LOGIN` after the console is up; the lower foreground/background
        // priority makes that ordering effective on a single TCG vCPU as well. `getty`
        // normalizes its own session priority when it (re)starts, so a console session never
        // inherits this value.
        let _ =
            raven_rt::priority::setpriority(raven_rt::priority::PRIO_PROCESS, 0, BACKGROUND_NICE);
        start_optional(core, &optional, only_unstarted);
    }
    None
}

/// Print the concise boot report and the health marker before the login starts.
fn print_boot_report(core: &Arc<Mutex<Core>>, skip: usize) {
    if console_quiet() {
        return;
    }
    let rows = {
        let guard = core.lock();
        let mut rows = Vec::new();
        for (index, service) in guard.supervisor.services().iter().enumerate() {
            if !guard.config.boot_trace || !service.enable || index == skip {
                continue;
            }
            let state = guard
                .supervisor
                .runtime()
                .get(index)
                .map(|runtime| runtime.state);
            rows.push((service.name.clone(), state));
        }
        rows
    };
    for (name, state) in rows {
        raven_rt::console_println!("{name}: {}", state.map_or("unknown", State::as_str));
    }
    let (health_due, health) = {
        let mut guard = core.lock();
        let due =
            !guard.health_written && guard.health.is_some() && guard.supervisor.health_ready();
        if due {
            guard.health_written = true;
        }
        (due, guard.health)
    };
    if health_due {
        raven_rt::console_println!("svcd: required services ready");
        if let Some(health) = health {
            match crate::health::mark(health) {
                Ok(()) => raven_rt::console_println!("svcd: health marker written"),
                Err(error) => raven_rt::console_eprintln!("svcd: health marker: {error}"),
            }
        }
    }
}

fn boot_arch() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        "x86_64"
    }
    #[cfg(target_arch = "aarch64")]
    {
        "aarch64"
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        "unknown"
    }
}

/// Select the bootstrap services and every dependency they need by service name or scheme.
fn bootstrap_selection(services: &[Manifest], pivot: bool) -> Vec<bool> {
    let mut selected = alloc::vec![false; services.len()];
    for seed in crate::boot_seeds::bootstrap_seeds(pivot) {
        if let Some(index) = services.iter().position(|service| service.name == *seed) {
            selected[index] = true;
        }
    }
    loop {
        let mut changed = false;
        for index in 0..services.len() {
            if !selected[index] {
                continue;
            }
            for need in &services[index].needs {
                let dependency = if need.starts_with("scheme:") {
                    services.iter().position(|service| {
                        service
                            .provides
                            .iter()
                            .any(|provide| provide.as_str() == need.as_str())
                    })
                } else {
                    services
                        .iter()
                        .position(|service| service.name.as_str() == need.as_str())
                };
                if let Some(dependency) = dependency
                    && !selected[dependency]
                {
                    selected[dependency] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            return selected;
        }
    }
}

/// Render the plan as one space-separated line, optionally filtered to `selected`.
fn plan_text(supervisor: &Supervisor, selected: Option<&[bool]>) -> String {
    let mut text = String::new();
    for wave in &supervisor.plan().waves {
        for &index in wave {
            if let Some(selected) = selected
                && !selected.get(index).copied().unwrap_or(false)
            {
                continue;
            }
            let Some(service) = supervisor.services().get(index) else {
                continue;
            };
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(&service.name);
        }
    }
    if text.is_empty() {
        text.push_str("(none)");
    }
    text
}

/// Mount the root filesystem at `/root`, read and merge its service set.
///
/// The `blockd -> fsd-ufs -> vfsd` chain can be present without a real root device (the release
/// QEMU profile). Mounting `ufs:` in that state leaves a dangling `/root`: readdir lists the
/// mountpoint while lstat fails. Probe the root scheme first, and if a later step fails, unmount
/// before falling back to the initfs plan so no dangling entry survives.
fn activate_root(core: &Arc<Mutex<Core>>) -> Result<(), String> {
    // A root-capable image has `/etc/services.d` on the UFS root; activate_root needs it anyway.
    // A legacy/test image may carry a real UFS tree without a service set: keep the `/root`
    // mount so the card stays visible, but do not claim a merged root and let the caller start
    // the initfs plan (the read-only/RW card probes mount the tree themselves). An image with
    // no `ufs:` scheme at all (the initfs/release image) must not create a broken mount.
    if let Err(error) = raven_rt::fs::read_dir("ufs:/etc/services.d") {
        if raven_rt::fs::read_dir("ufs:/").is_err() {
            return Err(alloc::format!(
                "/root: no UFS root device ({})",
                error.description()
            ));
        }
        raven_rt::fs::mount("/root", "ufs:")
            .map_err(|error| alloc::format!("/root mount failed: {}", error.description()))?;
        raven_rt::console_println!("svcd: root mounted at /root");
        return Err(alloc::format!(
            "/root: no UFS service set ({})",
            error.description()
        ));
    }
    raven_rt::fs::mount("/root", "ufs:")
        .map_err(|error| alloc::format!("/root mount failed: {}", error.description()))?;
    raven_rt::console_println!("svcd: root mounted at /root");
    let result = activate_mounted_root(core, "/root");
    if result.is_err()
        && let Err(error) = raven_rt::fs::umount("/root")
    {
        raven_rt::console_println!(
            "svcd: /root: cannot unmount after a failed activation: {}",
            error.description()
        );
    }
    result
}

/// True when the bootstrap profile requests the UFS root at `/` instead of `/root`.
fn pivot_requested() -> bool {
    match raven_rt::fs::read_to_vec("file:/etc/raven/root-mode") {
        Ok(bytes) => bytes == b"pivot" || bytes == b"pivot\n",
        Err(_) => false,
    }
}

/// Pivot the namespace root to the UFS root.
///
/// The vfsd mount at `/` replaces the initfs root and keeps `/dev`, `/tmp` and every other
/// non-root mount. The bootstrap services keep their open files; new path resolution (the root
/// service set, login/getty and the tools) comes from UFS. A failed merge restores the initfs.
fn activate_pivot_root(core: &Arc<Mutex<Core>>) -> Result<(), String> {
    if let Err(error) = raven_rt::fs::read_dir("ufs:/etc/services.d") {
        return Err(alloc::format!(
            "/: no UFS root device ({})",
            error.description()
        ));
    }
    raven_rt::fs::mount("/", "ufs:")
        .map_err(|error| alloc::format!("/ pivot mount failed: {}", error.description()))?;
    ROOT_PIVOTED.store(true, Ordering::Release);
    raven_rt::console_println!("svcd: root pivoted to UFS at /");
    let result = activate_mounted_root(core, "");
    if result.is_err() {
        if let Err(error) = raven_rt::fs::mount("/", "initfs:") {
            raven_rt::console_println!(
                "svcd: /: cannot restore the initfs root: {}",
                error.description()
            );
        }
        ROOT_PIVOTED.store(false, Ordering::Release);
        return result;
    }
    Ok(())
}

/// Read and merge the mounted root's services. The mount must already have succeeded.
fn activate_mounted_root(core: &Arc<Mutex<Core>>, root: &str) -> Result<(), String> {
    let services = read_services_at(root)?;
    let overrides = read_overrides_at(root)?;
    let root_count = services.len();
    let root_names: Vec<String> = services
        .iter()
        .map(|service| service.name.clone())
        .collect();
    let mut guard = core.lock();
    let added = guard
        .supervisor
        .merge(services, overrides.as_ref())
        .map_err(describe_merge_error)?;
    let total = guard.supervisor.len();
    guard.root_exec.resize(total, false);
    for name in &root_names {
        if let Some(index) = guard.supervisor.find(name) {
            guard.root_exec[index] = true;
        }
    }
    if guard.config.boot_trace {
        raven_rt::console_println!("svcd: root services={} added={}", root_count, added);
        raven_rt::console_println!("svcd: service plan: {}", plan_text(&guard.supervisor, None));
    }
    Ok(())
}

fn read_services_at(root: &str) -> Result<Vec<Manifest>, String> {
    let services_dir = alloc::format!("file:{root}/etc/services.d");
    let entries = raven_rt::fs::read_dir(&services_dir)
        .map_err(|error| alloc::format!("{root}/etc/services.d: {}", error.description()))?;
    let mut names: Vec<String> = entries
        .into_iter()
        .map(|entry| entry.name)
        .filter(|name| name.ends_with(".toml"))
        .collect();
    names.sort();
    let mut services = Vec::new();
    for name in names {
        let path = alloc::format!("file:{root}/etc/services.d/{name}");
        let data = raven_rt::fs::read_to_vec(&path)
            .map_err(|error| alloc::format!("{path}: {}", error.description()))?;
        let text = core::str::from_utf8(&data).map_err(|_| alloc::format!("{path}: not UTF-8"))?;
        match Manifest::parse(text) {
            Ok(manifest) => services.push(manifest),
            Err(error) => raven_rt::console_println!(
                "svcd: {root}/etc/services.d/{name}: {}",
                describe_parse_error(&error)
            ),
        }
    }
    Ok(services)
}

fn read_overrides_at(root: &str) -> Result<Option<Overrides>, String> {
    let path = alloc::format!("file:{root}/etc/rc.conf");
    match raven_rt::fs::read_to_vec(&path) {
        Ok(data) => {
            let text = core::str::from_utf8(&data)
                .map_err(|_| alloc::format!("{root}/etc/rc.conf: not UTF-8"))?;
            parse_overrides(text).map(Some).map_err(|error| {
                alloc::format!("{root}/etc/rc.conf: {}", describe_parse_error(&error))
            })
        }
        Err(raven_abi::errno::Errno::ENOENT) => Ok(None),
        Err(error) => Err(alloc::format!(
            "{root}/etc/rc.conf: {}",
            error.description()
        )),
    }
}

/// The health record on the mounted root, read after the mount/pivot.
fn read_health_at(root: &str) -> Option<Health> {
    let path = alloc::format!("file:{root}/etc/boot-health");
    match raven_rt::fs::read_to_vec(&path) {
        Ok(bytes) => parse_health_bytes(&alloc::format!("{root}/etc/boot-health"), &bytes),
        Err(Errno::ENOENT) => None,
        Err(error) => {
            raven_rt::console_println!("svcd: /root/etc/boot-health: {}", error.description());
            None
        }
    }
}

/// Legacy images carry the same record in the initfs.
fn read_initfs_health(initfs: &Initfs<'_>) -> Option<Health> {
    let entry = initfs.find_metadata(crate::health::HEALTH_PATH)?;
    with_initfs_entry(entry, |data| {
        parse_health_bytes(crate::health::HEALTH_PATH, data)
    })
    .unwrap_or_else(|error| {
        raven_rt::console_println!(
            "svcd: {}: {}",
            crate::health::HEALTH_PATH,
            error.description()
        );
        None
    })
}

fn parse_health_bytes(path: &str, bytes: &[u8]) -> Option<Health> {
    let Ok(text) = core::str::from_utf8(bytes) else {
        raven_rt::console_println!("svcd: {path}: not UTF-8");
        return None;
    };
    match crate::health::parse(text) {
        Some(health) => Some(health),
        None => {
            raven_rt::console_println!("svcd: {path}: malformed health record");
            None
        }
    }
}

fn describe_merge_error(error: MergeError) -> String {
    match error {
        MergeError::ShuttingDown => "shutdown has frozen the service graph".to_string(),
        MergeError::UnknownService(service) => {
            alloc::format!("root rc.conf names unknown service `{service}`")
        }
        MergeError::Graph(error) => describe_graph_error(&error),
    }
}

/// True when `index` should start from the root filesystem.
pub(crate) fn service_root_exec(core: &Arc<Mutex<Core>>, index: usize) -> bool {
    core.lock().root_exec.get(index).copied().unwrap_or(false)
}

/// Reap completed workers and execute queued control requests from `svc:`.
pub(crate) fn pump(core: &Arc<Mutex<Core>>) {
    let (starts, terminations, finished) = {
        let mut guard = core.lock();
        if guard.supervisor.recovery_pending() {
            let recovered = guard.supervisor.resume_shutdown_services(now_ms());
            guard.pending_starts.extend(recovered);
        }
        let finished: Vec<_> = guard
            .worker_threads
            .extract_if(.., |worker| worker.is_finished())
            .collect();
        (
            core::mem::take(&mut guard.pending_starts),
            core::mem::take(&mut guard.pending_terminations),
            finished,
        )
    };
    for worker in finished {
        let _ = worker.join();
    }
    for handle in terminations {
        // The worker owns the handle and observes the terminal state through PROC_WAIT.
        let _ = raven_rt::proc_terminate(handle, 0);
    }
    for request in starts {
        let should_start = { core.lock().supervisor.should_start(request) };
        if should_start {
            spawn_worker(core, request.index, request.generation);
        }
    }
}

/// Start one worker thread for `index`.
pub(crate) fn spawn_worker(core: &Arc<Mutex<Core>>, index: usize, generation: u64) {
    let argument = ((generation as usize) << 32) | (index & 0xFFFF_FFFF);
    match raven_rt::thread::spawn(crate::worker::thread, argument, 96 * 1024) {
        Ok(thread) => core.lock().worker_threads.push(thread),
        Err(_) => {
            let notices = {
                let mut guard = core.lock();
                guard.supervisor.spawn_failed(
                    index,
                    generation,
                    "cannot create the worker thread".to_string(),
                )
            };
            emit(core, &notices);
        }
    }
}

/// Print the supervisor's notices.
pub(crate) fn emit(core: &Arc<Mutex<Core>>, notices: &[Notice]) {
    if notices.is_empty() {
        wake_supervisor();
        return;
    }
    let guard = core.lock();
    for notice in notices {
        match notice {
            Notice::Up(index) => {
                if let Some(service) = guard.supervisor.services().get(*index) {
                    // The login service is started last; its banner/login must be the final
                    // console output, so its lifecycle line is part of the boot report instead.
                    if service.name == "getty" {
                        continue;
                    }
                    raven_rt::console_println!("svcd: {} up", service.name);
                    emit_ready_timing(&guard, *index, "ready_at");
                }
            }
            Notice::Failed(index, reason) => {
                if let Some(service) = guard.supervisor.services().get(*index) {
                    raven_rt::console_println!("svcd: {} failed: {}", service.name, reason);
                    emit_ready_timing(&guard, *index, "finished_at");
                }
            }
            Notice::CrashLoop(index) => {
                if let Some(service) = guard.supervisor.services().get(*index) {
                    raven_rt::console_println!("svcd: {} crash loop, giving up", service.name);
                }
            }
            Notice::Unavailable(index, reason) => {
                if let Some(service) = guard.supervisor.services().get(*index) {
                    raven_rt::console_println!("svcd: {} unavailable: {}", service.name, reason);
                    emit_ready_timing(&guard, *index, "finished_at");
                }
            }
        }
    }
    drop(guard);
    wake_supervisor();
}

/// Print per-unit timing when boot tracing is explicitly enabled.
fn emit_ready_timing(guard: &Core, index: usize, finish_label: &str) {
    if !guard.config.boot_trace {
        return;
    }
    let Some(service) = guard.supervisor.services().get(index) else {
        return;
    };
    let Some(timing) = guard
        .supervisor
        .runtime()
        .get(index)
        .map(|runtime| runtime.ready_timing)
    else {
        return;
    };
    if timing.spawned_ms.is_none() {
        return;
    }
    raven_rt::console_println!(
        "{}",
        crate::state::format_ready_timing(&service.name, &timing, finish_label)
    );
}

/// Spawn `manifest.exec` with its args, environment and grants.
pub(crate) fn spawn_service(manifest: &Manifest, from_root: bool) -> Result<Handle, String> {
    let initfs = {
        let guard = INITFS.lock();
        guard.as_ref().copied()
    };
    let Some(initfs) = initfs else {
        return Err("initfs is not mapped".to_string());
    };
    let mut grants = Vec::new();
    crate::grants::validate_consumers(&manifest.name, &manifest.namespace_exact)?;
    let specs = crate::grants::parse_grants(&manifest.name, &manifest.grants)?;
    for spec in specs {
        grants.push(Grant {
            handle: spec.handle(),
            rights: spec.rights(),
        });
    }
    let args: Vec<&str> = manifest.args.iter().map(String::as_str).collect();
    let environment: Vec<String> = manifest
        .env
        .iter()
        .map(|(key, value)| alloc::format!("{key}={value}"))
        .collect();
    let environment: Vec<&str> = environment.iter().map(String::as_str).collect();
    let options = SpawnOptions {
        args: &args,
        env: &environment,
    };
    let mut prefixes = namespace_prefixes();
    // K156: a manifest may name schemes that register after the service starts (a late
    // `net:` or `nic:` provider). Granting the name prefix before the child's first
    // thread makes the later registration visible without adding a boot-closure wait.
    for name in &manifest.namespace {
        if !prefixes.iter().any(|prefix| prefix == name) {
            prefixes.push(name.clone());
        }
    }

    if from_root {
        let path = if ROOT_PIVOTED.load(Ordering::Acquire) {
            manifest.exec.to_string()
        } else {
            alloc::format!("file:/root{}", manifest.exec)
        };
        let mut sys = GrantSys {
            grants: grants.clone(),
            exact: &manifest.namespace_exact,
            prefixes: prefixes.clone(),
            grants_sent: false,
        };
        match raven_rt::spawn::spawn_file_image_with_exec(&path, &manifest.exec, &options, &mut sys)
        {
            Ok(child) => return Ok(child),
            Err(SpawnError::FileNotFound) => {
                raven_rt::console_println!(
                    "svcd: {}: {} not found, using initfs {}",
                    manifest.name,
                    path,
                    manifest.exec
                );
            }
            Err(error) => return Err(describe_spawn(error)),
        }
    }

    let mut sys = GrantSys {
        grants,
        exact: &manifest.namespace_exact,
        prefixes,
        grants_sent: false,
    };
    // A service has no controlling terminal. Give its shell and children `/dev/null` on fds
    // 0..2; an empty fd map leaves them with no standard descriptors, which breaks utilities
    // that read or write them (ssh-keygen, sshd). A service that declares a readiness file gets
    // its stderr transferred to that file, so the daemon's own log line is also the readiness
    // signal and a startup error is not discarded.
    let null = raven_scheme::Client::new()
        .open(
            "file:/dev/null",
            u32::from(
                OpenFlags::from_linux(O_RDWR)
                    .map_err(|_| "invalid null open flags".to_string())?
                    .to_wire(),
            ),
        )
        .ok();
    let log_path = manifest.ready_file.trim();
    let log = if log_path.is_empty() {
        None
    } else {
        OpenFlags::from_linux(O_WRONLY | O_CREAT | O_TRUNC)
            .ok()
            .and_then(|flags| {
                raven_scheme::Client::new()
                    .open(
                        &alloc::format!("file:{}", log_path),
                        u32::from(flags.to_wire()),
                    )
                    .ok()
            })
    };
    let fdmap =
        crate::service::service_fdmap(null.map(|handle| handle.0), log.map(|handle| handle.0));
    let zero = [0u8; 128];
    let attributes = SpawnAttributes {
        fdmap: &fdmap,
        sigmask: &zero,
        sigdefault: &zero,
        ignored: &zero,
    };
    let spawned = raven_rt::spawn::spawn_verified_with_attributes(
        &initfs,
        &manifest.exec,
        &options,
        &attributes,
        &mut sys,
    )
    .map_err(describe_spawn);
    if let Some(handle) = null {
        let _ = raven_scheme::Client::new().close(handle);
    }
    if let Some(handle) = log {
        let _ = raven_scheme::Client::new().close(handle);
    }
    spawned
}

/// Scheme prefixes to grant to the next child.
///
/// The service set names every scheme a provider publishes or needs; a scheme with no enabled
/// provider is registered at runtime. Granting its prefix before the child's first thread makes
/// the later `block:`/`ufs:`/`disk:` registration visible without changing the kernel snapshot.
fn namespace_prefixes() -> Vec<String> {
    match core_handle() {
        Some(core) => core.lock().supervisor.dynamic_scheme_prefixes(),
        None => Vec::new(),
    }
}

/// The current monotonic time in milliseconds.
pub(crate) fn now_ms() -> u64 {
    match raven_rt::clock_get(clock::MONOTONIC) {
        Ok(time) => {
            let seconds = u64::try_from(time.tv_sec).unwrap_or(0);
            let nanos = u64::try_from(time.tv_nsec).unwrap_or(0);
            seconds
                .saturating_mul(1_000)
                .saturating_add(nanos / 1_000_000)
        }
        Err(_) => FALLBACK_MS.fetch_add(1, Ordering::Relaxed),
    }
}

/// The process-wide core, once `run` has initialised it.
pub(crate) fn core_handle() -> Option<Arc<Mutex<Core>>> {
    CORE.lock().clone()
}

/// Move the registered `svc:` server into its thread.
pub(crate) fn take_server() -> Option<Server> {
    SERVER.lock().take()
}

#[derive(Clone, Copy)]
struct Grant {
    handle: Handle,
    rights: Rights,
}

struct GrantSys<'a> {
    grants: Vec<Grant>,
    exact: &'a [String],
    prefixes: Vec<String>,
    grants_sent: bool,
}

impl GrantSys<'_> {
    /// Transfer every manifest grant into `proc` once.
    ///
    /// The root grant must be installed while the child still has only handles 0..=2, so it
    /// lands at `Handle::ROOT_DEVICE`; the stdio fdmap is transferred afterwards.
    fn send_grants(&mut self, proc: Handle) -> Result<(), Errno> {
        if self.grants_sent {
            return Ok(());
        }
        for grant in &self.grants {
            raven_rt::handle_transfer(proc, grant.handle, grant.rights)?;
        }
        self.grants_sent = true;
        Ok(())
    }
}

impl Sys for GrantSys<'_> {
    fn proc_create(&mut self) -> Result<Handle, Errno> {
        let proc = RtSys.proc_create()?;
        for name in self.exact {
            if let Err(error) = raven_scheme::namespace::allow_exact(proc, name) {
                RtSys.discard_child(proc);
                return Err(error);
            }
        }
        for prefix in &self.prefixes {
            if let Err(error) = raven_scheme::namespace::allow_prefix(proc, prefix) {
                RtSys.discard_child(proc);
                return Err(error);
            }
        }
        Ok(proc)
    }

    fn memobj_create(&mut self, len: usize) -> Result<Handle, Errno> {
        RtSys.memobj_create(len)
    }

    fn map(
        &mut self,
        proc: Handle,
        memobj: Handle,
        offset: usize,
        addr: usize,
        len: usize,
        flags: usize,
    ) -> Result<usize, Errno> {
        RtSys.map(proc, memobj, offset, addr, len, flags)
    }

    fn unmap(&mut self, proc: Handle, addr: usize, len: usize) -> Result<(), Errno> {
        RtSys.unmap(proc, addr, len)
    }

    fn protect(
        &mut self,
        proc: Handle,
        addr: usize,
        len: usize,
        protection: u8,
    ) -> Result<(), Errno> {
        RtSys.protect(proc, addr, len, protection)
    }

    fn thread_create(
        &mut self,
        proc: Handle,
        entry: usize,
        stack_top: usize,
        arg: usize,
    ) -> Result<Handle, Errno> {
        self.send_grants(proc)?;
        RtSys.thread_create(proc, entry, stack_top, arg)
    }

    fn handle_close(&mut self, handle: Handle) -> Result<(), Errno> {
        RtSys.handle_close(handle)
    }

    fn write_parent_mem(&mut self, addr: usize, bytes: &[u8]) {
        RtSys.write_parent_mem(addr, bytes);
    }
}

impl HandleTransfer for GrantSys<'_> {
    fn transfer_to(&mut self, destination: Handle, source: Handle) -> Result<Handle, Errno> {
        raven_rt::handle_transfer(destination, source, Rights::ALL)
    }

    fn prepare_child(&mut self, child: Handle) -> Result<(), Errno> {
        self.send_grants(child)
    }
}

fn read_config(initfs: &Initfs<'_>) -> Config {
    let Some(entry) = initfs.find_metadata("/etc/svcd.conf") else {
        return Config::default();
    };
    let (config, warnings) =
        match with_initfs_entry(entry, |data| core::str::from_utf8(data).map(config::parse)) {
            Ok(Ok(parsed)) => parsed,
            Ok(Err(_)) => {
                raven_rt::console_println!("svcd: /etc/svcd.conf: not UTF-8");
                return Config::default();
            }
            Err(error) => {
                raven_rt::console_println!("svcd: /etc/svcd.conf: {}", error.description());
                return Config::default();
            }
        };
    for warning in warnings {
        raven_rt::console_println!("svcd: /etc/svcd.conf: {}", warning);
    }
    config
}

fn is_manifest_path(path: &[u8]) -> bool {
    path.starts_with(b"/etc/services.d/") && path.ends_with(b".toml")
}

/// Render an archive path for a diagnostic; a non-UTF-8 name is shown as a placeholder.
fn display_path(path: &[u8]) -> &str {
    core::str::from_utf8(path).unwrap_or("<non-UTF-8>")
}

fn describe_spawn(error: SpawnError) -> String {
    match error {
        SpawnError::NotFound => "executable not found in the initfs".to_string(),
        SpawnError::FileNotFound => "executable not found on the file server".to_string(),
        SpawnError::BadElf(error) => alloc::format!("bad ELF: {error:?}"),
        SpawnError::HasInterpreter => "ELF interpreter is not supported".to_string(),
        SpawnError::TooLarge => "image is too large".to_string(),
        SpawnError::BadCwd => "invalid working directory".to_string(),
        SpawnError::Sys(error) => error.description().to_string(),
    }
}

/// Render one manifest parse error for `svcd: <file>: <error>`.
pub(crate) fn describe_parse_error(error: &ParseError) -> String {
    let detail = match &error.kind {
        ParseErrorKind::Syntax => "syntax error".to_string(),
        ParseErrorKind::UnknownKey(key) => alloc::format!("unknown key `{key}`"),
        ParseErrorKind::DuplicateKey(key) => alloc::format!("duplicate key `{key}`"),
        ParseErrorKind::MissingKey(key) => alloc::format!("missing key `{key}`"),
        ParseErrorKind::InvalidValue(key) => alloc::format!("invalid value for `{key}`"),
        ParseErrorKind::IntegerOutOfRange(key) => {
            alloc::format!("value out of range for `{key}`")
        }
        ParseErrorKind::InvalidName => "invalid service name".to_string(),
        ParseErrorKind::InvalidExec => "exec must be an absolute path".to_string(),
        ParseErrorKind::TooLarge => "value too large".to_string(),
    };
    alloc::format!("line {}: {}", error.line, detail)
}

/// Render one dependency-graph error for the fatal `svcd: <reason>` line.
pub(crate) fn describe_graph_error(error: &GraphError) -> String {
    match error {
        GraphError::TooLarge => "too many services".to_string(),
        GraphError::Missing { service, need } => {
            alloc::format!("service `{service}` needs `{need}`, which is not provided")
        }
        GraphError::AmbiguousProvider => "ambiguous service name or scheme provider".to_string(),
        GraphError::Cycle(cycle) => {
            alloc::format!("dependency cycle: {}", cycle.join(" -> "))
        }
    }
}

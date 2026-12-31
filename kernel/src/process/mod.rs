// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Process creation, the first `/init` process, and user-mode fault handling.
//!
//! S08 has one thread per process. The process owns its address space and handle table; the
//! single thread owns the kernel stack used by syscall and trap entry.

pub mod anchors;
pub mod duplex;
pub mod exec;
pub mod handle;
pub mod pipe;
pub mod priority;
pub mod robust;
pub mod session;
pub mod status;
pub mod thread;
pub mod tty;

use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU64, Ordering};

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
#[cfg(target_arch = "aarch64")]
use raven_abi::layout::aarch64::{USER_END, USER_MIN};
#[cfg(target_arch = "x86_64")]
use raven_abi::layout::x86_64::{USER_END, USER_MIN};
use raven_abi::types::{Handle, prot};
use raven_elf::{Elf, ElfError, LoadMode, Machine, MapStep, StepKind};
use raven_handles::HandleTable;
use raven_kmem::Shared;
use raven_rmm::{MapError, PageFlags, PageSize, PhysAddr, VirtAddr};
use raven_usercopy::UserSlice;
use raven_vma::Backing;
use spin::Mutex;

#[cfg(target_arch = "aarch64")]
use crate::arch::aarch64::ipc::{
    self, PendingRequest, SchemeServer, capture::CaptureSlots, model::Namespace,
};
#[cfg(target_arch = "aarch64")]
use crate::arch::aarch64::syscall as arch_syscall;
#[cfg(target_arch = "x86_64")]
use crate::arch::x86_64::syscall as arch_syscall;
use crate::cmdline::CmdLine;
use crate::initfs;
#[cfg(target_arch = "x86_64")]
use crate::ipc::{self, PendingRequest, SchemeServer, capture::CaptureSlots, model::Namespace};
use crate::kprintln;
use crate::memory::aspace::AddressSpace;
use crate::memory::program_break::ProgramBreak;
use crate::memory::uspace::{ProtectDeferred, UserAddressSpace};
use crate::memory::{frame, paging};
use crate::sched::thread::Thread;
use crate::sched::wait::WaitQueue;
use crate::usercopy::copy_from_user;

/// `THREAD_KICK` bit 0: inspect the pending signal state (PG-7).
const KICK_CHECK: u32 = 1;

use self::handle::Object;
use self::status::{DefaultAction, RLIMIT_COUNT, Rlimit, SIGCHLD, default_limits};

/// Page size used by the user loader and stack.
const PAGE: u64 = 4096;
/// Size of the user stack mapping.
///
/// PG-49/PG-50: `raven_rt::spawn` sizes a child stack for `ARG_MAX` (128 KiB) plus the C8 arrays
/// and headroom. The first process gets the same 256 KiB mapping.
const USER_STACK_SIZE: u64 = crate::memory::aslr::STACK_SIZE;
/// Fixed user VA of the kernel-installed sigcode page.
///
/// C19 installs the return trampoline at exec, read-only+exec; every handler's frame return
/// address points here, so a new image can never inherit an entry address from the old one.
///
/// The page sits immediately below the lowest randomized kernel-built stack
/// (`USER_END - STACK_WINDOW - STACK_SIZE - STACK_GUARD`). It must not use the top stack page:
/// a userspace-spawned image places its initial stack near `USER_END`, and mapping the
/// trampoline there leaves the handler's return address non-executable. `raven_rt::spawn`
/// does not call the kernel stack builder, so the page is also installed lazily on the first
/// caught-signal delivery ([`Process::ensure_sigcode_page`]).
#[cfg(target_arch = "x86_64")]
pub const SIGCODE_BASE: u64 = raven_abi::layout::x86_64::USER_END
    - crate::memory::aslr::STACK_WINDOW
    - crate::memory::aslr::STACK_SIZE
    - crate::memory::aslr::STACK_GUARD
    - PAGE;
/// `mov eax, SIGRETURN; syscall; ud2`: the only job of the sigcode trampoline.
#[cfg(target_arch = "x86_64")]
pub const SIGCODE: [u8; 9] = [
    0xB8,
    raven_abi::signal::SIGRETURN as u8,
    0,
    0,
    0,
    0x0F,
    0x05,
    0x0F,
    0x0B,
];
/// Fixed user VA of the aarch64 sigcode page (below the randomized stack window, same as
/// x86_64; see the x86_64 comment for the spawn-stack collision).
#[cfg(target_arch = "aarch64")]
pub const SIGCODE_BASE: u64 = USER_END
    - crate::memory::aslr::STACK_WINDOW
    - crate::memory::aslr::STACK_SIZE
    - crate::memory::aslr::STACK_GUARD
    - PAGE;
/// `mov x8, #SIGRETURN; svc #0`: the aarch64 sigcode trampoline.
#[cfg(target_arch = "aarch64")]
pub const SIGCODE: [u8; 8] = crate::arch::aarch64::signal::SIGCODE;
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// True only while PID 1's stack is built.
///
/// PID 1 is the named, unprotected bootstrap stage: it is a `no_std` program that does not link
/// the libc start and must reach its first instruction even when no qualified seed exists (for
/// example the `entropy=none` contract test). Every later stack build fails closed instead.
static BOOTSTRAP_STACK: AtomicBool = AtomicBool::new(false);
/// S36 vfsd map/unmap baseline (`frame::stats().allocated_bytes` at the exit-88 marker).
static S36_MAP_BASE: AtomicU64 = AtomicU64::new(0);
/// S36 lock/time churn baseline (`frame::stats().allocated_bytes` at the exit-90 marker).
static S36_LOCK_BASE: AtomicU64 = AtomicU64::new(0);
/// Process objects currently alive (S36 diagnostic).
static LIVE_PROCESSES: AtomicU64 = AtomicU64::new(0);

/// Count a newly created process object (S36 diagnostic).
fn note_process_created() {
    LIVE_PROCESSES.fetch_add(1, Ordering::Relaxed);
}

/// Number of live `Process` allocations (S36 diagnostic).
pub fn live_processes() -> u64 {
    LIVE_PROCESSES.load(Ordering::Acquire)
}

/// Every process ever created, weakly (S36b leaked-reference diagnostic only).
static ALL_PROCESSES: Mutex<Vec<Weak<Process>>> = Mutex::new(Vec::new());

/// Remember a new process so the diagnostic can inspect leaked objects after the pid registry
/// dropped them (S36b only).
fn note_process_weak(process: &Arc<Process>) {
    let mut registry = ALL_PROCESSES.lock();
    // A Weak keeps the ArcInner allocation alive after the Process value is dropped. This
    // diagnostic registry must not retain the block of every exited process: drop dead entries
    // before adding the new one, so it tracks live processes only (the ALL_THREADS pattern).
    registry.retain(|weak| weak.strong_count() > 0);
    registry.push(Arc::downgrade(process));
}

/// Live scheme requests held by each process list, including leaked processes (S36b diagnostic).
///
/// Returns `(client_total, active_total, queued_total, top_client_pid, top_client_total,
/// top_queue_pid, top_queued_total)`.
pub fn request_holder_stats() -> [u64; 7] {
    let mut stats = [0u64; 7];
    for weak in ALL_PROCESSES.lock().iter() {
        let Some(process) = weak.upgrade() else {
            continue;
        };
        let client = process.client_requests.lock().len() as u64;
        let active = process.active_requests.lock().len() as u64;
        let queued = process.scheme_queue.lock().len() as u64;
        stats[0] = stats[0].saturating_add(client);
        stats[1] = stats[1].saturating_add(active);
        stats[2] = stats[2].saturating_add(queued);
        if client > stats[4] {
            stats[4] = client;
            stats[3] = process.id;
        }
        if queued > stats[6] {
            stats[6] = queued;
            stats[5] = process.id;
        }
    }
    stats
}

/// Opcode histogram of the largest server request queue (S36b diagnostic).
///
/// Returns `(close, dup, open, other, top_queue_pid)`. It names the request kind that is
/// accumulating on the server that does not drain its queue.
pub fn queue_opcode_stats() -> [u64; 5] {
    let mut top_pid = 0u64;
    let mut top_len = 0usize;
    for weak in ALL_PROCESSES.lock().iter() {
        let Some(process) = weak.upgrade() else {
            continue;
        };
        let len = process.scheme_queue.lock().len();
        if len > top_len {
            top_len = len;
            top_pid = process.id;
        }
    }
    let mut stats = [0u64; 5];
    stats[4] = top_pid;
    for weak in ALL_PROCESSES.lock().iter() {
        let Some(process) = weak.upgrade() else {
            continue;
        };
        if process.id != top_pid {
            continue;
        }
        for request in process.scheme_queue.lock().iter() {
            match request.opcode {
                crate::ipc::protocol::Opcode::Close => stats[0] = stats[0].saturating_add(1),
                crate::ipc::protocol::Opcode::Dup => stats[1] = stats[1].saturating_add(1),
                crate::ipc::protocol::Opcode::Open => stats[2] = stats[2].saturating_add(1),
                _ => stats[3] = stats[3].saturating_add(1),
            }
        }
    }
    stats
}

/// State of the largest server request queue's owner (S36b diagnostic).
pub fn queue_owner_state() -> [u64; 6] {
    let top_pid = queue_opcode_stats()[4];
    for weak in ALL_PROCESSES.lock().iter() {
        let Some(process) = weak.upgrade() else {
            continue;
        };
        if process.id != top_pid {
            continue;
        }
        let state = match *process.state.lock() {
            ProcessState::Created => 0,
            ProcessState::Running => 1,
            ProcessState::Exited => 2,
        };
        return [
            top_pid,
            state,
            process.last_syscall.load(Ordering::Acquire),
            u64::from(process.in_syscall.load(Ordering::Acquire)),
            process.wait_object.load(Ordering::Acquire),
            process.threads.load(Ordering::Acquire) as u64,
        ];
    }
    [0; 6]
}

/// Leaked-process reference histogram (S36b diagnostic).
///
/// Returns `(leaked, external_refs_1, external_refs_2, external_refs_3plus, self_handles,
/// dead_handles_in_all_processes, leaked_threads, ..., zombie_refs, self_process)`. The
/// `external` count excludes the diagnostic's temporary upgrade, so it is the number of real
/// owners still holding the torn-down process.
///
/// `leaked` counts only processes that are neither the caller's own process (which is still on
/// its exit stack) nor a zombie retained for `PROC_WAIT`. Both are legitimate owners; counting
/// them as leaks made the S170 churn gate fail on the process that printed the row.
pub fn leaked_process_stats() -> [u64; 16] {
    let mut stats = [0u64; 16];
    let self_process = current();
    let processes: alloc::vec::Vec<Arc<Process>> = ALL_PROCESSES
        .lock()
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    stats[10] = processes.len() as u64;
    for (index, process) in processes.iter().enumerate() {
        if !processes
            .iter()
            .take(index)
            .any(|previous| Arc::ptr_eq(previous, process))
        {
            stats[11] = stats[11].saturating_add(1);
        }
    }
    for process in &processes {
        if !process.torn_down.load(Ordering::Acquire) {
            continue;
        }
        if self_process
            .as_ref()
            .is_some_and(|own| Arc::ptr_eq(own, process))
        {
            stats[15] = stats[15].saturating_add(1);
            continue;
        }
        if ZOMBIES
            .lock()
            .iter()
            .any(|zombie| Arc::ptr_eq(zombie, process))
        {
            stats[14] = stats[14].saturating_add(1);
            continue;
        }
        stats[0] = stats[0].saturating_add(1);
        stats[6] = stats[6].saturating_add(u64::from(process.threads.load(Ordering::Acquire)));
        let external = Arc::strong_count(process).saturating_sub(1);
        match external {
            0 => {}
            1 => stats[1] = stats[1].saturating_add(1),
            2 => stats[2] = stats[2].saturating_add(1),
            _ => stats[3] = stats[3].saturating_add(1),
        }
        process.handles.lock().for_each_live(|_, object, _, _| {
            if let crate::process::handle::Object::Process(target) = object {
                if Arc::ptr_eq(target, process) {
                    stats[4] = stats[4].saturating_add(1);
                }
                if target.torn_down.load(Ordering::Acquire) {
                    stats[5] = stats[5].saturating_add(1);
                }
            }
            if let crate::process::handle::Object::Thread(thread) = object
                && thread.process.torn_down.load(Ordering::Acquire)
            {
                stats[9] = stats[9].saturating_add(1);
            }
        });
        for holder in &processes {
            holder.handles.lock().for_each_live(|_, object, _, _| {
                if let crate::process::handle::Object::SchemeFile(file) = object
                    && Arc::ptr_eq(&file.server, process)
                {
                    stats[7] = stats[7].saturating_add(1);
                }
            });
            let mut check = |request: &Shared<crate::ipc::PendingRequest>| {
                if Arc::ptr_eq(&request.server, process)
                    || request
                        .file
                        .as_ref()
                        .is_some_and(|file| Arc::ptr_eq(&file.server, process))
                {
                    stats[8] = stats[8].saturating_add(1);
                }
                if Arc::ptr_eq(&request.client, process) {
                    stats[12] = stats[12].saturating_add(1);
                }
            };
            for request in holder.scheme_queue.lock().iter() {
                check(request);
            }
            for request in holder.active_requests.lock().iter() {
                check(request);
            }
            for request in holder.client_requests.lock().iter() {
                check(request);
            }
            if holder
                .ctty
                .lock()
                .as_ref()
                .is_some_and(|ctty| Arc::ptr_eq(&ctty.file().server, process))
            {
                stats[13] = stats[13].saturating_add(1);
            }
        }
    }
    stats
}

/// Name every leaked process and the handle that still holds it (`s36-holders`).
///
/// The histogram in [`leaked_process_stats`] covers the request queues, process and scheme-file
/// handles, threads and controlling-terminal files. A reference kept by a *server-side* request
/// handle is none of those, so this row prints the leaked pid and scans every handle table for
/// each object that can carry a `Process` reference. It runs only in the diagnostic image.
fn print_leaked_process_holders() {
    let self_process = current();
    let processes: Vec<Arc<Process>> = ALL_PROCESSES
        .lock()
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    let zombies: Vec<(u64, usize, bool)> = ZOMBIES
        .lock()
        .iter()
        .map(|zombie| {
            (
                zombie.id,
                Arc::strong_count(zombie),
                zombie.reaped.load(Ordering::Acquire),
            )
        })
        .collect();
    for (pid, refs, reaped) in zombies {
        kprintln!("s36: zombie pid={pid} refs={refs} reaped={reaped}");
    }
    for process in &processes {
        if !process.torn_down.load(Ordering::Acquire) {
            continue;
        }
        if self_process
            .as_ref()
            .is_some_and(|own| Arc::ptr_eq(own, process))
        {
            continue;
        }
        if ZOMBIES
            .lock()
            .iter()
            .any(|zombie| Arc::ptr_eq(zombie, process))
        {
            continue;
        }
        let ppid = process.ids.lock().ppid;
        let reaped = process.reaped.load(Ordering::Acquire);
        let state = match *process.state.lock() {
            ProcessState::Created => "created",
            ProcessState::Running => "running",
            ProcessState::Exited => "exited",
        };
        let thread_objects = crate::sched::thread::process_thread_refs(process);
        kprintln!(
            "s36: leak pid={} ppid={} cmd={} refs={} threads={} state={state} reaped={reaped} thread_objects={thread_objects}",
            process.id,
            ppid,
            process.command.lock(),
            Arc::strong_count(process),
            process.threads.load(Ordering::Acquire)
        );
        for parent in &processes {
            if parent.id != ppid {
                continue;
            }
            let parent_state = match *parent.state.lock() {
                ProcessState::Created => "created",
                ProcessState::Running => "running",
                ProcessState::Exited => "exited",
            };
            kprintln!(
                "s36: leak-parent pid={} refs={} threads={} state={parent_state} last_syscall={} in_syscall={} wait_object={}",
                parent.id,
                Arc::strong_count(parent),
                parent.threads.load(Ordering::Acquire),
                parent.last_syscall.load(Ordering::Acquire),
                parent.in_syscall.load(Ordering::Acquire),
                parent.wait_object.load(Ordering::Acquire)
            );
        }
        for holder in &processes {
            holder.handles.lock().for_each_live(|_, object, _, _| {
                let kind = match object {
                    crate::process::handle::Object::Process(target)
                        if Arc::ptr_eq(target, process) =>
                    {
                        Some("process")
                    }
                    crate::process::handle::Object::Thread(thread)
                        if Arc::ptr_eq(&thread.process, process) =>
                    {
                        Some("thread")
                    }
                    crate::process::handle::Object::SchemeFile(file)
                        if Arc::ptr_eq(&file.server, process) =>
                    {
                        Some("file-server")
                    }
                    crate::process::handle::Object::SchemeRequest(request) => {
                        if Arc::ptr_eq(&request.client, process) {
                            Some("request-client")
                        } else if Arc::ptr_eq(&request.server, process) {
                            Some("request-server")
                        } else if request
                            .file
                            .as_ref()
                            .is_some_and(|file| Arc::ptr_eq(&file.server, process))
                        {
                            Some("request-file")
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(kind) = kind {
                    kprintln!("s36: leak-holder pid={} kind={kind}", holder.id);
                }
            });
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        anchors::release(self.id);
        LIVE_PROCESSES.fetch_sub(1, Ordering::AcqRel);
        let authority = self.exec_authority.load(Ordering::Acquire);
        if !authority.is_null() {
            // SAFETY: `seal_exec_authority` publishes exactly one `Box::into_raw` pointer and
            // never replaces it. `Drop` runs after the last `Arc<Process>` reference is gone,
            // so no reader can hold the pointer any more.
            unsafe { drop(Box::from_raw(authority)) };
        }
    }
}

/// S36 timeout-retention baseline: live non-idle Threads at exit 90.
static S36_TIMEOUT_LIVE: AtomicU64 = AtomicU64::new(0);
/// S36 timeout-retention baseline: queued timeout sleepers at exit 90.
static S36_TIMEOUT_SLEEPERS: AtomicU64 = AtomicU64::new(0);
/// S36 timeout-retention gate, parsed once at boot so the exit path does not re-parse the
/// command line on a small kernel stack.
static S36_TIMEOUTCHECK: AtomicBool = AtomicBool::new(false);

/// Record the boot-time S36 gate flags before any process can exit.
///
/// Only the x86_64 boot path calls this today; the shared exit path still reads the flags.
#[cfg_attr(
    target_arch = "aarch64",
    allow(dead_code, reason = "aarch64 boot does not call the S36 gate parser")
)]
pub fn configure_gates(cmdline: &CmdLine) {
    S36_TIMEOUTCHECK.store(cmdline.get("s36-timeoutcheck").is_some(), Ordering::Release);
}

/// Live process ids. The weak references never keep a process alive; teardown removes its entry,
/// and lookup removes an entry whose last strong reference has already gone.
static PID_REGISTRY: Mutex<BTreeMap<u64, Weak<Process>>> = Mutex::new(BTreeMap::new());
/// Exited processes retained until a wait consumes their status.
///
/// The pid registry is weak so a process that is done and has no handles disappears; a zombie
/// must remain visible to `PROC_WAIT_EX` by pid even when the parent closed its process handle
/// (and after its parent exits and it is reparented to init).
static ZOMBIES: Mutex<Vec<Arc<Process>>> = Mutex::new(Vec::new());

/// Parent, process-group and session membership indexes over the pid registry.
///
/// FreeBSD keeps the same three relationships as lists inside `struct proc` (`p_children`),
/// `struct pgrp` (`pg_members`) and the session/pgrp reference counts (`sess_hold`,
/// `sess_release`; `sys/kern/kern_exit.c`, `sys/kern/kern_proc.c`). Raven stores ids in the
/// process, so the equivalent membership lives in this one table: a wait, group signal,
/// reparent walk or session release reads only its own bucket instead of snapshotting the whole
/// registry. The table is updated at register/unregister and whenever `ppid`, `pgid` or `sid`
/// changes, so it never drifts from `ProcessIds`.
struct ProcessIndex {
    children: BTreeMap<u64, BTreeSet<u64>>,
    groups: BTreeMap<u64, BTreeSet<u64>>,
    sessions: BTreeMap<u64, BTreeSet<u64>>,
    // Probe-context ancestry needs an allocation-free lookup by child PID.
    #[cfg(feature = "boot-modules")]
    parents: BTreeMap<u64, u64>,
}

impl ProcessIndex {
    const fn new() -> Self {
        Self {
            children: BTreeMap::new(),
            groups: BTreeMap::new(),
            sessions: BTreeMap::new(),
            #[cfg(feature = "boot-modules")]
            parents: BTreeMap::new(),
        }
    }

    fn insert(&mut self, id: u64, ids: &ProcessIds) {
        index_insert(&mut self.children, ids.ppid, id);
        index_insert(&mut self.groups, ids.pgid, id);
        index_insert(&mut self.sessions, ids.sid, id);
        #[cfg(feature = "boot-modules")]
        self.parents.insert(id, ids.ppid);
    }

    fn remove(&mut self, id: u64, ids: &ProcessIds) {
        index_remove(&mut self.children, ids.ppid, id);
        index_remove(&mut self.groups, ids.pgid, id);
        index_remove(&mut self.sessions, ids.sid, id);
        #[cfg(feature = "boot-modules")]
        self.parents.remove(&id);
    }
}

/// Membership index over the live pid registry.
static PROCESS_INDEX: Mutex<ProcessIndex> = Mutex::new(ProcessIndex::new());

fn index_insert(map: &mut BTreeMap<u64, BTreeSet<u64>>, key: u64, id: u64) {
    map.entry(key).or_default().insert(id);
}

fn index_remove(map: &mut BTreeMap<u64, BTreeSet<u64>>, key: u64, id: u64) {
    if let Some(members) = map.get_mut(&key) {
        members.remove(&id);
        if members.is_empty() {
            let _ = map.remove(&key);
        }
    }
}

fn index_move(map: &mut BTreeMap<u64, BTreeSet<u64>>, old: u64, new: u64, id: u64) {
    if old != new {
        index_remove(map, old, id);
    }
    index_insert(map, new, id);
}

fn index_pids(map: &BTreeMap<u64, BTreeSet<u64>>, key: u64) -> Vec<u64> {
    map.get(&key)
        .map(|members| members.iter().copied().collect())
        .unwrap_or_default()
}

/// Snapshot the pids of the direct children of `ppid`.
pub fn child_pids(ppid: u64) -> Vec<u64> {
    index_pids(&PROCESS_INDEX.lock().children, ppid)
}

/// Snapshot the pids of the members of process group `pgid`.
pub fn group_pids(pgid: u64) -> Vec<u64> {
    index_pids(&PROCESS_INDEX.lock().groups, pgid)
}

/// Snapshot the pids of the members of session `sid`.
pub fn session_member_pids(sid: u64) -> Vec<u64> {
    index_pids(&PROCESS_INDEX.lock().sessions, sid)
}

/// Live processes in `pgid`, resolved from the group index only.
pub fn group_processes(pgid: u64) -> Vec<Arc<Process>> {
    group_pids(pgid)
        .into_iter()
        .filter_map(lookup_pid)
        .filter(|process| {
            process.ids.lock().pgid == pgid && *process.state.lock() != ProcessState::Exited
        })
        .collect()
}

/// Move `pid` to `new` in the process-group index.
pub(crate) fn move_group(pid: u64, old: u64, new: u64) {
    index_move(&mut PROCESS_INDEX.lock().groups, old, new, pid);
}

/// Move `pid` to `new` in the session index.
pub(crate) fn move_session(pid: u64, old: u64, new: u64) {
    index_move(&mut PROCESS_INDEX.lock().sessions, old, new, pid);
}

/// Move `pid` to `new` in the parent index.
pub(crate) fn move_parent(pid: u64, old: u64, new: u64) {
    let mut index = PROCESS_INDEX.lock();
    index_move(&mut index.children, old, new, pid);
    #[cfg(feature = "boot-modules")]
    index.parents.insert(pid, new);
}

/// Walk one coherent ancestry snapshot with no allocation or wait in probe context.
#[cfg(feature = "boot-modules")]
pub(crate) fn trace_is_progeny_of(mut pid: u64, ancestor: u64) -> Result<bool, Errno> {
    if pid == ancestor {
        return Ok(true);
    }
    let index = PROCESS_INDEX.try_lock().ok_or(Errno::EAGAIN)?;
    // Cap the cost while the engine holds local interrupts masked.
    for _ in 0..128 {
        if pid == 0 {
            return Ok(false);
        }
        pid = *index.parents.get(&pid).ok_or(Errno::EAGAIN)?;
        if pid == ancestor {
            return Ok(true);
        }
    }
    Err(Errno::EOVERFLOW)
}

/// Process lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessState {
    /// `PROC_CREATE` made the process but it has no thread yet.
    Created,
    /// At least one thread has been created and the process has not exited.
    Running,
    /// All threads are gone; waiters have been woken and the address space is released.
    Exited,
}

/// Process identity and credentials shared by the P2a syscall slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessIds {
    /// Parent process id.
    pub ppid: u64,
    /// Process group id.
    pub pgid: u64,
    /// Session id.
    pub sid: u64,
    /// Real user id.
    pub uid: u32,
    /// Effective user id.
    pub euid: u32,
    /// Real group id.
    pub gid: u32,
    /// Effective group id.
    pub egid: u32,
    /// Saved user id.
    pub suid: u32,
    /// Saved group id.
    pub sgid: u32,
    /// Supplementary group list, in kernel storage order.
    pub groups: [u32; MAX_GROUPS],
    /// Number of valid entries in `groups`.
    pub group_count: u32,
}

/// Maximum supplementary groups stored by this slice.
pub const MAX_GROUPS: usize = 16;

/// `si_code` of a child status change (`CLD_EXITED`).
pub const CLD_EXITED_CODE: u32 = 1;
/// `si_code` of a plain user signal (`SI_USER`, FreeBSD `0x10001`).
pub const SI_USER_CODE: u32 = 0x0001_0001;
/// `si_code` of a queued signal (`SI_QUEUE`, FreeBSD `0x10002`).
pub const SI_QUEUE_CODE: u32 = 0x0001_0002;

/// One queued process signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingSignal {
    /// Signal number.
    pub signo: u32,
    /// Sender pid.
    pub sender: u64,
    /// `si_code` (`SI_USER`, `SI_QUEUE` or `CLD_EXITED`).
    pub code: u32,
    /// Sender real uid (`si_uid`).
    pub uid: u32,
    /// Queued `sigval` payload (`si_value`).
    pub value: u64,
}

/// `sigaction` handler value: the default action (`SIG_DFL`).
pub const SIG_DFL: u64 = 0;
/// `sigaction` handler value: ignore the signal (`SIG_IGN`).
pub const SIG_IGN: u64 = 1;

/// `SA_NOCLDSTOP` (FreeBSD `sys/sys/signal.h`).
pub const SA_NOCLDSTOP: u32 = 0x0008;
/// `SA_NOCLDWAIT` (FreeBSD `sys/sys/signal.h`).
pub const SA_NOCLDWAIT: u32 = 0x0020;
/// `SA_SIGINFO` (FreeBSD `sys/sys/signal.h`).
pub const SA_SIGINFO: u32 = 0x0040;
/// `SA_ONSTACK` (FreeBSD `sys/sys/signal.h`).
pub const SA_ONSTACK: u32 = 0x0001;
/// `SA_RESTART` (FreeBSD `sys/sys/signal.h`).
pub const SA_RESTART: u32 = 0x0002;
/// `SA_NODEFER` (FreeBSD `sys/sys/signal.h`).
pub const SA_NODEFER: u32 = 0x0010;
/// `SA_RESETHAND` (FreeBSD `sys/sys/signal.h`).
pub const SA_RESETHAND: u32 = 0x0004;
/// The flags `sigaction` stores (the donor `kern_sigaction` accepted set).
pub const SA_SUPPORTED: u32 =
    SA_NOCLDSTOP | SA_NOCLDWAIT | SA_SIGINFO | SA_ONSTACK | SA_RESTART | SA_NODEFER | SA_RESETHAND;

/// `SIG_BLOCK` (`sigprocmask`, FreeBSD value).
pub const SIG_BLOCK: i32 = 1;
/// `SIG_UNBLOCK` (`sigprocmask`, FreeBSD value).
pub const SIG_UNBLOCK: i32 = 2;
/// `SIG_SETMASK` (`sigprocmask`, FreeBSD value).
pub const SIG_SETMASK: i32 = 3;

/// `SS_ONSTACK`: the thread is currently on its alternate stack.
pub const SS_ONSTACK: u32 = 1;
/// `SS_DISABLE`: no alternate stack.
pub const SS_DISABLE: u32 = 4;
/// Minimum alternate stack size (FreeBSD `__MINSIGSTKSZ`).
#[cfg(target_arch = "x86_64")]
pub const MINSIGSTKSZ: u64 = 2048;
/// Minimum alternate stack size (FreeBSD `__MINSIGSTKSZ`).
#[cfg(target_arch = "aarch64")]
pub const MINSIGSTKSZ: u64 = 4096;
/// Minimum alternate stack size (FreeBSD `__MINSIGSTKSZ`).
#[cfg(target_arch = "riscv64")]
pub const MINSIGSTKSZ: u64 = 4096;

/// One per-process signal disposition (the FreeBSD `struct sigacts` fields Raven models).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SigAction {
    /// `SIG_DFL`, `SIG_IGN` or a user handler address.
    pub handler: u64,
    /// Signals blocked while this handler runs (signal 1 is bit 0).
    pub mask: u64,
    /// `SA_*` flags.
    pub flags: u32,
}

impl SigAction {
    /// The initial disposition: default action, no mask, no flags.
    pub const fn default_action() -> Self {
        Self {
            handler: SIG_DFL,
            mask: 0,
            flags: 0,
        }
    }

    /// True when a user handler catches the signal.
    pub const fn is_caught(&self) -> bool {
        self.handler > SIG_IGN
    }
}

/// Mask bit for signal `signo` (signal 1 is bit 0).
pub const fn signal_bit(signo: u32) -> u64 {
    if signo == 0 || signo > status::SIG_MAX {
        0
    } else {
        1u64 << signo.saturating_sub(1)
    }
}

/// Per-process signal dispositions (C19; FreeBSD `p_sigacts`).
///
/// The table is per process because a handler installed before `fork` is shared by the child,
/// while `execsigs` resets caught handlers and keeps `SIG_IGN` (FreeBSD `execsigs`). Index zero
/// is unused; signals are `1..=status::SIG_MAX`.
#[derive(Clone)]
pub struct SigActs {
    actions: Vec<SigAction>,
}

impl SigActs {
    /// A fresh table with every signal at `SIG_DFL`.
    ///
    /// The table lives on the heap: `Process` is built as a large stack temporary in the create
    /// path, and a 65-entry inline array pushed that frame into the kernel stack guard during the
    /// `signal-fault` child teardown.
    pub fn new() -> Self {
        Self {
            actions: vec![
                SigAction::default_action();
                (status::SIG_MAX as usize).saturating_add(1)
            ],
        }
    }

    /// One disposition; an out-of-range signal reads as `SIG_DFL`.
    pub fn get(&self, signo: u32) -> SigAction {
        self.actions
            .get(signo as usize)
            .copied()
            .unwrap_or_else(SigAction::default_action)
    }

    /// Store one disposition.
    pub fn set(&mut self, signo: u32, action: SigAction) {
        if let Some(slot) = self.actions.get_mut(signo as usize) {
            *slot = action;
        }
    }

    /// `execsigs`: caught handlers reset to `SIG_DFL`; `SIG_IGN` stays ignored.
    pub fn exec_reset(&mut self) {
        for action in self.actions.iter_mut().skip(1) {
            if action.handler != SIG_IGN {
                *action = SigAction::default_action();
            }
        }
    }
}

/// Per-thread signal state a forked child's first thread inherits.
///
/// This is the `fork1` half that belongs to the thread, not the process: the blocked mask and the
/// alternate-stack registration (`td_sigmask`, `td_sigstk`). Transient handler state is not
/// copied; the child's first thread starts outside any handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForkSignalState {
    /// Blocked mask inherited from the forking thread.
    pub mask: u64,
    /// Alternate-stack base, or zero when disabled.
    pub alt_sp: u64,
    /// Alternate-stack size.
    pub alt_size: u64,
    /// Alternate-stack flags (`SS_DISABLE` when disabled).
    pub alt_flags: u32,
}

impl ProcessIds {
    /// The kernel process identity.
    pub const fn kernel() -> Self {
        Self {
            ppid: 0,
            pgid: 0,
            sid: 0,
            uid: 0,
            euid: 0,
            gid: 0,
            egid: 0,
            suid: 0,
            sgid: 0,
            groups: [0; MAX_GROUPS],
            group_count: 0,
        }
    }

    /// Identity inherited from a parent process.
    pub const fn inherited(parent: &Self, ppid: u64) -> Self {
        Self {
            ppid,
            pgid: parent.pgid,
            sid: parent.sid,
            uid: parent.uid,
            euid: parent.euid,
            gid: parent.gid,
            egid: parent.egid,
            suid: parent.suid,
            sgid: parent.sgid,
            groups: parent.groups,
            group_count: parent.group_count,
        }
    }
}

/// Resolve a client path against a per-process root.
///
/// Both `root` and `path` are lexical: `.` is dropped, `..` pops but clamps at the root, and
/// the result is absolute and free of a trailing slash. A root of `/` is the unrooted view.
pub(crate) fn resolve_root_path(root: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let mut result = String::new();
    if root != "/" {
        result.push_str(root);
    }
    for part in parts {
        result.push('/');
        result.push_str(part);
    }
    if result.is_empty() {
        result.push('/');
    }
    result
}

/// Maximum command-name bytes stored in a process record.
pub const MAX_COMMAND: usize = 256;

/// Truncate a command name to [`MAX_COMMAND`] bytes without splitting UTF-8.
#[must_use]
pub fn truncate_command(text: &str) -> String {
    String::from(command_prefix(text))
}

fn command_prefix(text: &str) -> &str {
    let mut end = 0usize;
    for (index, character) in text.char_indices() {
        let next = index.saturating_add(character.len_utf8());
        if next > MAX_COMMAND {
            break;
        }
        end = next;
    }
    &text[..end]
}

/// Pick the command name from `argv[0]`, falling back to the image path.
pub fn command_from_argv(argv: &[&[u8]], path: &[u8]) -> Result<String, Errno> {
    let bytes = argv.first().copied().unwrap_or(path);
    let text = core::str::from_utf8(bytes)
        .ok()
        .filter(|text| !text.is_empty())
        .or_else(|| core::str::from_utf8(path).ok())
        .unwrap_or("?");
    let prefix = command_prefix(text);
    let mut command = String::new();
    command
        .try_reserve_exact(prefix.len())
        .map_err(|_| Errno::ENOMEM)?;
    command.push_str(prefix);
    Ok(command)
}

/// A process.
/// Per-process resource counters reported through `getrusage(2)`.
///
/// Boxed in [`Process`] for the same reason FreeBSD keeps the equivalent accounting in the
/// heap-allocated `struct proc`: the create path builds `Process` as a stack temporary, and the
/// compile-time bound below pins that stack frame. The counters are updated from fault and
/// scheduler paths on every CPU, so each field is atomic.
pub struct UsageCounters {
    /// Completed logical I/O (read bytes, write bytes, successful read/write calls).
    pub io: [AtomicU64; 4],
    /// TCP/UDP application payload bytes delivered and accepted by netd.
    pub net: [AtomicU64; 2],
    /// Minor (no I/O) page faults (`l_ru.ru_minflt`).
    pub minflt: AtomicU64,
    /// Major (I/O) page faults (`l_ru.ru_majflt`).
    pub majflt: AtomicU64,
    /// Voluntary context switches (`l_ru.ru_nvcsw`).
    pub nvcsw: AtomicU64,
    /// Involuntary context switches (`l_ru.ru_nivcsw`).
    pub nivcsw: AtomicU64,
    /// Reaped children's minor faults, rolled up for `RUSAGE_CHILDREN`.
    pub child_minflt: AtomicU64,
    /// Reaped children's major faults, rolled up for `RUSAGE_CHILDREN`.
    pub child_majflt: AtomicU64,
    /// Reaped children's voluntary context switches.
    pub child_nvcsw: AtomicU64,
    /// Reaped children's involuntary context switches.
    pub child_nivcsw: AtomicU64,
}

impl UsageCounters {
    /// Zeroed counters for a new process.
    pub const fn new() -> Self {
        Self {
            io: [const { AtomicU64::new(0) }; 4],
            net: [const { AtomicU64::new(0) }; 2],
            minflt: AtomicU64::new(0),
            majflt: AtomicU64::new(0),
            nvcsw: AtomicU64::new(0),
            nivcsw: AtomicU64::new(0),
            child_minflt: AtomicU64::new(0),
            child_majflt: AtomicU64::new(0),
            child_nvcsw: AtomicU64::new(0),
            child_nivcsw: AtomicU64::new(0),
        }
    }
}

impl Default for UsageCounters {
    fn default() -> Self {
        Self::new()
    }
}

/// One executable virtual-memory range bound by a credential transition.
///
/// The range is the loaded image, not the file metadata: the userspace spawner maps the image
/// first and `PROC_EXEC_CRED` snapshots the result. A thread may only start inside these ranges
/// from outside the elevated process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecRange {
    start: u64,
    end: u64,
}

impl ExecRange {
    fn contains(self, address: u64) -> bool {
        self.start <= address && address < self.end
    }

    fn overlaps(self, start: u64, end: u64) -> bool {
        self.start < end && start < self.end
    }
}

/// The trusted startup values the kernel publishes into a credential-transition stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecImage {
    /// Entry of the first thread: the interpreter entry when there is one, else the main entry.
    pub entry: u64,
    /// Main-image entry (`AT_ENTRY`).
    pub main_entry: u64,
    /// Address of the main image's program headers (`AT_PHDR`).
    pub phdr: u64,
    /// Interpreter load bias (`AT_BASE`), or zero without an interpreter.
    pub base: u64,
    /// Number of program headers (`AT_PHNUM`).
    pub phnum: u64,
}

/// Execution authority sealed into a process by `PROC_EXEC_CRED`.
///
/// NetBSD binds the image to the credential change inside `execve` because the kernel loads it
/// (`sys/kern/kern_exec.c` `credexec` and `sys/kern/exec_elf.c` `elf_load_interp`). Raven has no
/// `execve`: the userspace spawner maps the image and then asks the kernel for the transition, so
/// the transition binds the already-loaded executable VMAs and refuses every later external
/// construction of the elevated process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecAuthority {
    ranges: Vec<ExecRange>,
    objects: Vec<u64>,
    image: ExecImage,
    /// True when this authority was copied into a `PROC_FORK` child.
    forked: bool,
}

impl ExecAuthority {
    /// Snapshot the executable image, excluding the kernel-owned signal trampoline page.
    ///
    /// `SIGCODE_BASE` is `READ|EXEC` in every address space and is not part of the authorized
    /// image; a thread entry there would invoke the kernel signal-return trampoline with a
    /// caller-chosen stack, so it never becomes a legal external start address.
    ///
    /// Every remaining executable VMA must be wholly backed by one of `images`. After
    /// [`bind_exec_image`](bind_exec_image) those are the kernel-owned private objects that
    /// replaced the authenticated file pages; an executable VMA backed by anything else (a
    /// caller object, the initfs, or a mapping that spans two objects) is refused with `EPERM`.
    fn snapshot(
        space: &UserAddressSpace,
        images: &[u64],
        image: ExecImage,
        forked: bool,
    ) -> Result<Self, Errno> {
        let mut ranges = Vec::new();
        for vma in space.vmas().iter() {
            if vma.prot() & (prot::EXEC as u8) == 0 || vma.start() == SIGCODE_BASE {
                continue;
            }
            let start = space.object_at(vma.start()).ok_or(Errno::EPERM)?;
            let end = space
                .object_at(vma.end().saturating_sub(1))
                .ok_or(Errno::EPERM)?;
            let contiguous = end.1.checked_sub(start.1) == Some(vma.len().saturating_sub(1));
            if start.0 != end.0 || !contiguous || !images.contains(&start.0) {
                return Err(Errno::EPERM);
            }
            ranges.push(ExecRange {
                start: vma.start(),
                end: vma.end(),
            });
        }
        if ranges.is_empty() {
            return Err(Errno::ENOEXEC);
        }
        Ok(Self {
            ranges,
            objects: images.to_vec(),
            image,
            forked,
        })
    }

    /// The attributed main-image and interpreter object ids.
    #[allow(
        dead_code,
        reason = "retained on the sealed authority for diagnostics; the entry and mapping checks use the ranges"
    )]
    pub fn objects(&self) -> &[u64] {
        &self.objects
    }

    fn authorizes_entry(&self, entry: u64) -> bool {
        self.ranges.iter().any(|range| range.contains(entry))
    }

    /// The original constructor cannot edit any authenticated page, including
    /// data, or swap out a checked startup stack. A sealed fork retains its
    /// separate continuation and executable-range rules.
    fn authorize_image_write(&self, start: u64, end: u64, protection: u8) -> Result<(), Errno> {
        if !self.forked
            || protection & (prot::EXEC as u8) != 0
            || self.ranges.iter().any(|range| range.overlaps(start, end))
        {
            return Err(Errno::EPERM);
        }
        Ok(())
    }

    /// Admit the external first start.
    ///
    /// A fresh credential transition is started by the unprivileged constructor, so it must name
    /// exactly the ELF (or interpreter) entry the kernel parsed. A `PROC_FORK` child inherits the
    /// authority and is started by its already-sealed parent at the parent's continuation, so that
    /// case keeps the executable-range rule; the parent already holds the authority.
    fn authorize_start(
        &self,
        entry: u64,
        external: bool,
        caller_sealed: bool,
    ) -> Result<(), Errno> {
        if !external {
            return Ok(());
        }
        if self.forked {
            if caller_sealed && self.authorizes_entry(entry) {
                return Ok(());
            }
            return Err(Errno::EPERM);
        }
        if entry == self.image.entry {
            Ok(())
        } else {
            Err(Errno::EPERM)
        }
    }
}

/// C8 start-stack auxv keys the credential boundary validates or rewrites.
const AT_NULL: u64 = 0;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_BASE: u64 = 7;
const AT_ENTRY: u64 = 9;
const AT_SECURE: u64 = 23;
const AT_RANDOM: u64 = 25;
const AT_EXECFN: u64 = 31;
const AT_RAVEN_LIBC: u64 = 0x7007;
/// `AT_PHENT` and `AT_PAGESZ` for this ABI.
const PHENT_SIZE: u64 = 56;
const PAGE_SIZE_U64: u64 = raven_abi::PAGE_SIZE as u64;
const MAX_STACK_ARGC: u64 = 4096;
const MAX_STACK_ENV: u64 = 4096;
const MAX_STACK_AUXV: u64 = 64;
const MAX_STACK_STRING: u64 = 64 * 1024;
const STACK_WORD: u64 = 8;

/// Read one word from the C8 stack inside `[start, end)`.
fn stack_word(
    space: &mut UserAddressSpace,
    start: u64,
    end: u64,
    address: u64,
) -> Result<u64, Errno> {
    let finish = address.checked_add(STACK_WORD).ok_or(Errno::EPERM)?;
    if address < start || finish > end {
        return Err(Errno::EPERM);
    }
    let mut bytes = [0u8; 8];
    space
        .read_user(address, &mut bytes)
        .map_err(|_| Errno::EPERM)?;
    Ok(u64::from_le_bytes(bytes))
}

/// Write one word into the C8 stack inside `[start, end)`.
fn write_stack_word(
    space: &mut UserAddressSpace,
    start: u64,
    end: u64,
    address: u64,
    value: u64,
) -> Result<(), Errno> {
    let finish = address.checked_add(STACK_WORD).ok_or(Errno::EPERM)?;
    if address < start || finish > end {
        return Err(Errno::EPERM);
    }
    space
        .write_user(address, &value.to_le_bytes())
        .map_err(|_| Errno::EPERM)
}

/// Validate that `pointer..pointer + len` is inside the start stack.
fn validate_stack_pointer(start: u64, end: u64, pointer: u64, len: u64) -> Result<(), Errno> {
    let finish = pointer.checked_add(len).ok_or(Errno::EPERM)?;
    if pointer < start || finish > end {
        return Err(Errno::EPERM);
    }
    Ok(())
}

/// Validate that `pointer` names a NUL-terminated string inside the start stack.
fn validate_stack_string(
    space: &mut UserAddressSpace,
    start: u64,
    end: u64,
    pointer: u64,
) -> Result<(), Errno> {
    if pointer < start || pointer >= end {
        return Err(Errno::EPERM);
    }
    let limit = end.min(pointer.saturating_add(MAX_STACK_STRING));
    let mut address = pointer;
    while address < limit {
        let mut byte = [0u8; 1];
        space
            .read_user(address, &mut byte)
            .map_err(|_| Errno::EPERM)?;
        if byte[0] == 0 {
            return Ok(());
        }
        address = address.saturating_add(1);
    }
    Err(Errno::EPERM)
}

/// Validate and rewrite the caller-built C8 start stack before the elevated first thread exists.
///
/// The spawner builds argc/argv/envp/auxv and the strings in the target stack after the transition.
/// The kernel cannot let that stack choose the secure state or the startup image pointers: it
/// requires the standard entries, rewrites `AT_SECURE`, `AT_PHDR`, `AT_BASE`, `AT_ENTRY`,
/// `AT_PHNUM`, `AT_PHENT` and `AT_PAGESZ`, and validates the `AT_RANDOM` and `AT_EXECFN` pointers.
/// A stack that is not a bounded, well-formed C8 stack is refused.
fn rewrite_start_stack(
    space: &mut UserAddressSpace,
    stack_top: u64,
    image: &ExecImage,
) -> Result<(), Errno> {
    let vma = space
        .vmas()
        .find(stack_top.saturating_sub(1))
        .ok_or(Errno::EPERM)?;
    if vma.prot() & (prot::WRITE as u8) == 0 {
        return Err(Errno::EPERM);
    }
    let start = vma.start();
    let end = vma.end();
    if stack_top < start || stack_top >= end {
        return Err(Errno::EPERM);
    }
    space.detach_start_stack(start, end)?;
    let argc = stack_word(space, start, end, stack_top)?;
    if argc > MAX_STACK_ARGC {
        return Err(Errno::EPERM);
    }
    let argv = stack_top.checked_add(STACK_WORD).ok_or(Errno::EPERM)?;
    let argv_words = argc.checked_add(1).ok_or(Errno::EPERM)?;
    let envp = argv
        .checked_add(argv_words.checked_mul(STACK_WORD).ok_or(Errno::EPERM)?)
        .ok_or(Errno::EPERM)?;
    let mut env_count = 0u64;
    loop {
        let value = stack_word(
            space,
            start,
            end,
            envp.checked_add(env_count.checked_mul(STACK_WORD).ok_or(Errno::EPERM)?)
                .ok_or(Errno::EPERM)?,
        )?;
        if value == 0 {
            break;
        }
        env_count = env_count.checked_add(1).ok_or(Errno::EPERM)?;
        if env_count > MAX_STACK_ENV {
            return Err(Errno::EPERM);
        }
    }
    let auxv = envp
        .checked_add(
            env_count
                .checked_add(1)
                .and_then(|count| count.checked_mul(STACK_WORD))
                .ok_or(Errno::EPERM)?,
        )
        .ok_or(Errno::EPERM)?;
    let mut found = [false; 7];
    let mut index = 0u64;
    loop {
        let pair = auxv
            .checked_add(index.checked_mul(STACK_WORD * 2).ok_or(Errno::EPERM)?)
            .ok_or(Errno::EPERM)?;
        let key = stack_word(space, start, end, pair)?;
        let value_address = pair.checked_add(STACK_WORD).ok_or(Errno::EPERM)?;
        let value = stack_word(space, start, end, value_address)?;
        if key == AT_NULL {
            break;
        }
        match key {
            AT_SECURE => {
                found[0] = true;
                write_stack_word(space, start, end, value_address, 1)?;
            }
            AT_PHDR => {
                found[1] = true;
                write_stack_word(space, start, end, value_address, image.phdr)?;
            }
            AT_BASE => {
                found[2] = true;
                write_stack_word(space, start, end, value_address, image.base)?;
            }
            AT_ENTRY => {
                found[3] = true;
                write_stack_word(space, start, end, value_address, image.main_entry)?;
            }
            AT_PHNUM => {
                found[4] = true;
                write_stack_word(space, start, end, value_address, image.phnum)?;
            }
            AT_PHENT => {
                found[5] = true;
                write_stack_word(space, start, end, value_address, PHENT_SIZE)?;
            }
            AT_PAGESZ => {
                found[6] = true;
                write_stack_word(space, start, end, value_address, PAGE_SIZE_U64)?;
            }
            AT_RANDOM => validate_stack_pointer(start, end, value, 16)?,
            AT_RAVEN_LIBC => {
                let offset = initfs::lookup("/usr/lib/libc.so.1").map(|entry| entry.data_offset);
                write_stack_word(
                    space,
                    start,
                    end,
                    value_address,
                    exec::spawn_policy::bootstrap(image.base, offset),
                )?;
            }
            AT_EXECFN => validate_stack_string(space, start, end, value)?,
            _ => {}
        }
        index = index.checked_add(1).ok_or(Errno::EPERM)?;
        if index > MAX_STACK_AUXV {
            return Err(Errno::EPERM);
        }
    }
    if found.iter().all(|present| *present) {
        Ok(())
    } else {
        Err(Errno::EPERM)
    }
}

/// Authenticate a credential-transition image and bind it to kernel-owned pages.
///
/// The caller has read the open image file into `main_bytes` and mapped the main ELF and, when it
/// declares `PT_INTERP`, the interpreter into the target. NetBSD builds the image and interpreter
/// inside `execve` so the file and the image are one object (`sys/kern/exec_elf.c`
/// `elf_load_interp`); Raven must prove the same property at the credential boundary because the
/// userspace spawner built the mappings. This function:
///
/// * parses the authenticated bytes with `raven-elf`;
/// * requires the target's PT_LOAD VMAs (text, read-only data, writable data, GOT and BSS) to be
///   exactly the load plan of the main image and the boot-initfs interpreter at one bias each,
///   with the file-backed bytes equal to the authenticated bytes;
/// * replaces every one of those pages with a private `MemObject` owned by the kernel, so no
///   caller handle (and therefore no writable alias) exists for the sealed code or its control
///   data.
///
/// Returns the new object ids and the TLB ranges the caller must flush after dropping the
/// address-space lock. A failed verification returns `EPERM` before any page is replaced.
pub fn bind_exec_image(
    space: &mut UserAddressSpace,
    main_bytes: &[u8],
    image: &Shared<handle::MemObject>,
    interp: Option<&Shared<handle::MemObject>>,
) -> Result<(Vec<u64>, Vec<ProtectDeferred>, ExecImage), Errno> {
    let main = Elf::parse(main_bytes, TARGET_MACHINE, 0..USER_END).map_err(|_| Errno::ENOEXEC)?;
    let mut bound: Vec<(MapStep, &[u8])> = Vec::new();
    let (main_bias, main_steps) = verified_image_steps(space, &main, main_bytes, image)?;
    for step in main_steps {
        bound.push((step, main_bytes));
    }
    let main_entry = main.entry().checked_add(main_bias).ok_or(Errno::ENOEXEC)?;
    let phdr = main
        .phdr_vaddr()
        .and_then(|value| value.checked_add(main_bias))
        .unwrap_or(0);
    let phnum = u64::try_from(main.phnum()).map_err(|_| Errno::ENOEXEC)?;
    let mut start_entry = main_entry;
    let mut base = 0u64;
    if let Some(path) = main.interp() {
        let interp_object = interp.ok_or(Errno::EPERM)?;
        // PROC_EXEC loads the interpreter from the boot initfs; a credential transition must
        // accept the same trusted source and refuse a UFS-only interpreter instead of silently
        // trusting the caller's bytes.
        let entry = initfs::lookup(path).ok_or(Errno::EPERM)?;
        let interp_elf =
            Elf::parse(entry.data, TARGET_MACHINE, 0..USER_END).map_err(|_| Errno::EPERM)?;
        let (interp_bias, interp_steps) =
            verified_image_steps(space, &interp_elf, entry.data, interp_object)?;
        for step in interp_steps {
            if bound
                .iter()
                .any(|(existing, _)| existing.vaddr == step.vaddr)
            {
                return Err(Errno::EPERM);
            }
            bound.push((step, entry.data));
        }
        start_entry = interp_elf
            .entry()
            .checked_add(interp_bias)
            .ok_or(Errno::ENOEXEC)?;
        base = interp_bias;
    } else if interp.is_some() {
        return Err(Errno::EPERM);
    }
    // Every executable VMA must belong to the authenticated main image or interpreter. A page
    // the caller mapped outside both is exactly what the seal must not elevate.
    for vma in space.vmas().iter() {
        if vma.prot() & (prot::EXEC as u8) == 0 || vma.start() == SIGCODE_BASE {
            continue;
        }
        let known = bound.iter().any(|(step, _)| {
            step.vaddr == vma.start() && step.len == vma.len() && step.prot == vma.prot()
        });
        if !known {
            return Err(Errno::EPERM);
        }
    }
    let mut objects = Vec::with_capacity(bound.len());
    let mut deferred = Vec::with_capacity(bound.len());
    for (step, data) in bound {
        let mut page = Vec::new();
        page.try_reserve_exact(PAGE as usize)
            .map_err(|_| Errno::ENOMEM)?;
        page.resize(PAGE as usize, 0);
        match step.kind {
            StepKind::File { offset } => copy_page(data, offset, page.as_mut_slice())?,
            StepKind::CopyTail { offset, len } => {
                copy_page(
                    data,
                    offset,
                    page.get_mut(..len as usize).ok_or(Errno::EINVAL)?,
                )?;
            }
            StepKind::Zero => {}
        }
        let object = handle::MemObject::from_bytes(&page)?;
        objects.push(object.id());
        deferred.push(space.remap_image_private(step.vaddr, step.len, step.prot, object)?);
    }
    Ok((
        objects,
        deferred,
        ExecImage {
            entry: start_entry,
            main_entry,
            phdr,
            base,
            phnum,
        },
    ))
}

/// The load plan of `elf` at one bias, verified against the target's PT_LOAD VMAs.
///
/// The bias is derived from the target, never assumed: for each executable VMA attributed to
/// `object` and each executable segment, the difference is a candidate, and the plan at that bias
/// must reproduce the VMAs the caller mapped for every segment. The file-backed bytes are
/// compared with `data`; a zero tail has no file bytes and is replaced with zeros by the caller.
fn verified_image_steps(
    space: &UserAddressSpace,
    elf: &Elf<'_>,
    data: &[u8],
    object: &Shared<handle::MemObject>,
) -> Result<(u64, Vec<MapStep>), Errno> {
    let exec_segments: Vec<raven_elf::Segment> = elf
        .segments()
        .filter(|segment| segment.prot & (prot::EXEC as u8) != 0)
        .collect();
    if exec_segments.is_empty() {
        return Err(Errno::ENOEXEC);
    }
    let mut candidates = Vec::new();
    for vma in space.vmas().iter() {
        if vma.prot() & (prot::EXEC as u8) == 0 || vma.start() == SIGCODE_BASE {
            continue;
        }
        // A legitimate image may map its executable partial file page (`CopyTail`) from a
        // caller-created one-page staging object rather than `id` (see `copy_tail` in
        // raven-spawn). Propose the bias from every executable VMA; `verify_image_step` still
        // checks the full plan geometry and the object/byte provenance of every File step, and
        // `bind_exec_image` later rejects any executable VMA outside the plan.
        for segment in &exec_segments {
            let Some(bias) = vma.start().checked_sub(segment.vaddr & !(PAGE - 1)) else {
                continue;
            };
            if bias.is_multiple_of(PAGE) {
                candidates.push(bias);
            }
        }
    }
    candidates.sort_unstable();
    candidates.dedup();
    for bias in candidates {
        let Ok(plan) = raven_elf::plan_load_biased(elf, PAGE, bias, LoadMode::Copy) else {
            continue;
        };
        let steps: Vec<MapStep> = plan.collect();
        if steps.is_empty() {
            continue;
        }
        if steps
            .iter()
            .all(|step| verify_image_step(space, data, object, step).is_ok())
        {
            return Ok((bias, steps));
        }
    }
    Err(Errno::EPERM)
}

/// Verify one plan step against the target VMA and the authenticated file bytes.
fn verify_image_step(
    space: &UserAddressSpace,
    data: &[u8],
    object: &Shared<handle::MemObject>,
    step: &MapStep,
) -> Result<(), Errno> {
    let vma = space.vmas().find(step.vaddr).ok_or(Errno::EPERM)?;
    if vma.start() != step.vaddr || vma.len() != step.len || vma.prot() != step.prot {
        return Err(Errno::EPERM);
    }
    let (file_offset, file_len) = match step.kind {
        StepKind::File { offset } => (offset, PAGE),
        StepKind::CopyTail { offset, len } => {
            if !offset.is_multiple_of(PAGE) {
                return Err(Errno::EPERM);
            }
            // The spawner maps a partial file tail through a fresh zero-filled one-page object,
            // not through the main image object: the bytes after the segment's file end must be
            // zero even when the same file page contains the next segment's bytes. Verify the
            // VMA is a single contiguous mapping, then let `bind_exec_image` copy the trusted
            // file bytes into its kernel-owned private page (the mapped caller object is never
            // executed and is remapped away below).
            let (start_id, start_offset) = space.object_at(step.vaddr).ok_or(Errno::EPERM)?;
            let (end_id, end_offset) = space
                .object_at(step.vaddr.saturating_add(step.len).saturating_sub(1))
                .ok_or(Errno::EPERM)?;
            let contiguous =
                end_offset.checked_sub(start_offset) == Some(step.len.saturating_sub(1));
            if start_id != end_id || !contiguous {
                return Err(Errno::EPERM);
            }
            if len == 0 || len >= PAGE {
                return Err(Errno::EPERM);
            }
            return Ok(());
        }
        StepKind::Zero => return Ok(()),
    };
    if !file_offset.is_multiple_of(PAGE) {
        return Err(Errno::EPERM);
    }
    let (start_id, start_offset) = space.object_at(step.vaddr).ok_or(Errno::EPERM)?;
    let (end_id, end_offset) = space
        .object_at(step.vaddr.saturating_add(step.len).saturating_sub(1))
        .ok_or(Errno::EPERM)?;
    if start_id != object.id() || end_id != start_id {
        return Err(Errno::EPERM);
    }
    if end_offset.checked_sub(start_offset) != Some(step.len.saturating_sub(1)) {
        return Err(Errno::EPERM);
    }
    if start_offset != file_offset {
        return Err(Errno::EPERM);
    }
    let start = usize::try_from(file_offset).map_err(|_| Errno::EPERM)?;
    let len = usize::try_from(file_len).map_err(|_| Errno::EPERM)?;
    let end = start.checked_add(len).ok_or(Errno::EPERM)?;
    let expected = data.get(start..end).ok_or(Errno::EPERM)?;
    if object_bytes(object, file_offset, file_len)? != expected {
        return Err(Errno::EPERM);
    }
    Ok(())
}

/// Copy `len` authenticated bytes at `offset` into `destination`.
fn copy_page(data: &[u8], offset: u64, destination: &mut [u8]) -> Result<(), Errno> {
    let start = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
    let end = start.checked_add(destination.len()).ok_or(Errno::EINVAL)?;
    let source = data.get(start..end).ok_or(Errno::EINVAL)?;
    destination.copy_from_slice(source);
    Ok(())
}

/// Borrow `len` bytes at `offset` from a present memory-object page.
fn object_bytes(object: &Shared<handle::MemObject>, offset: u64, len: u64) -> Result<&[u8], Errno> {
    let page = offset / PAGE;
    let inside = offset % PAGE;
    if inside.checked_add(len).is_none_or(|end| end > PAGE) {
        return Err(Errno::EPERM);
    }
    let physical = object.frame_at(page).ok_or(Errno::EPERM)?;
    let pointer = frame::phys_to_virt(frame::PhysAddr(physical));
    if pointer.is_null() {
        return Err(Errno::EPERM);
    }
    // SAFETY: `physical` is a present frame of `object`, the HHDM pointer covers the whole frame,
    // and `inside + len` was bounded to one page. The returned slice borrows the object, so the
    // frame cannot be freed while it is read.
    Ok(unsafe {
        core::slice::from_raw_parts(
            pointer.add(usize::try_from(inside).unwrap_or(0)),
            len as usize,
        )
    })
}

/// Process-local S911 wait-scope evidence counters, keyed by pid.
///
/// Kept out of `Process`: the struct is already at its 1536-byte create-path budget. The map is
/// touched only when `s911-waitcheck` enabled the evidence, so the default kernel pays one
/// relaxed atomic load and nothing else.
#[derive(Clone, Copy, Default)]
struct WaitProbe {
    /// Candidate-list allocations made by this process's waits and signals.
    allocations: u32,
    /// Process entries examined by this process's waits and signals.
    examined: u32,
    /// Session members examined when this process exited.
    release: u32,
    /// Children examined while reparenting this process's children.
    reparent: u32,
}

/// S911 evidence counters by pid.
static WAIT_PROBES: Mutex<BTreeMap<u64, WaitProbe>> = Mutex::new(BTreeMap::new());
/// True when `s911-waitcheck` enabled the S911 exit counters.
static S911_EVIDENCE: AtomicU32 = AtomicU32::new(0);

/// S911 evidence is enabled.
const S911_ENABLED: u32 = 1;
/// S911 evidence is disabled.
const S911_DISABLED: u32 = 2;

/// Whether the S911 evidence flag is set on the boot command line (parsed once).
fn wait_evidence_enabled() -> bool {
    match S911_EVIDENCE.load(Ordering::Relaxed) {
        S911_ENABLED => true,
        S911_DISABLED => false,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s911-waitcheck" || token.starts_with("s911-waitcheck="));
            S911_EVIDENCE.store(
                if enabled { S911_ENABLED } else { S911_DISABLED },
                Ordering::Relaxed,
            );
            enabled
        }
    }
}

/// Update the probe counters of `pid`; a no-op unless the S911 evidence flag is set.
fn update_wait_probe(pid: u64, update: impl FnOnce(&mut WaitProbe)) {
    if !wait_evidence_enabled() {
        return;
    }
    let mut probes = WAIT_PROBES.lock();
    update(probes.entry(pid).or_default());
}

pub struct Process {
    /// Canonical trace role label (zero for ordinary or multi-role processes).
    pub dtrace_role: core::sync::atomic::AtomicU8,
    /// Process id (PID 1 for the first process).
    pub id: u64,
    /// Parent, group, session and credentials.
    pub ids: Mutex<ProcessIds>,
    /// File-creation mask (FreeBSD `p_pd->pd_cmask`).
    ///
    /// Kernel state, not a libc cell: `PROC_UMASK` swaps it atomically, `PROC_CREATE` and
    /// `PROC_FORK` inherit it, and `PROC_EXEC` preserves it. Only [`raven_abi::types::umask`]
    /// permission bits are ever stored.
    pub umask: AtomicU32,
    /// Path used to start the process.
    pub path: String,
    /// Command name shown to `ps` (argv[0], replaced by exec and copied by fork).
    pub command: Mutex<String>,
    /// Trace-visible image basename and initial argv, owned by this exec image.
    #[cfg(feature = "boot-modules")]
    pub(crate) exec_metadata: Mutex<crate::module::exec_metadata::ExecMetadata>,
    #[cfg(feature = "boot-modules")]
    pub(crate) module_helper: AtomicPtr<core::ffi::c_void>,
    /// POSIX nice value (`-20..19`); inherited by `PROC_FORK` and preserved by exec.
    pub nice: AtomicI32,
    /// Controlling terminal acquired by this process, if any.
    pub ctty: Mutex<Option<Arc<tty::Ctty>>>,
    /// User address space (`None` for the kernel process or an exited process).
    pub address_space: Mutex<Option<UserAddressSpace>>,
    /// Process break: the initial heap base and the byte-exact current break.
    ///
    /// NetBSD `p_vmspace->vm_daddr`/`vm_dsize` equivalent. `PROC_FORK` copies the value because
    /// the child clones the heap mappings; `PROC_EXEC` resets it to the new image end.
    pub program_break: Mutex<ProgramBreak>,
    /// Handle table.
    pub handles: Mutex<HandleTable<Object>>,
    /// Exit code once the process exits.
    pub exit_code: AtomicI32,
    /// Live thread count.
    pub threads: AtomicU32,
    /// Live threads created for this process (weak; the scheduler owns the strong reference).
    pub threads_live: Mutex<Vec<Weak<Thread>>>,
    /// True once the process is terminal: none of its threads may run user code again.
    pub exiting: AtomicBool,
    /// True once the one-shot teardown has released the address space and handle table.
    pub torn_down: AtomicBool,
    /// Exit status becomes waitable only after VM, descriptors and session accounting retire.
    pub exit_ready: AtomicBool,
    /// Number of timer objects created by this process and still alive.
    pub timer_count: Arc<AtomicU32>,
    /// Bytes of DMA buffers created by this process and still alive.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))] // S21b DMA syscalls are x86-64.
    pub dma_bytes: Arc<AtomicU64>,
    /// Lifecycle state, guarded so `PROC_WAIT` cannot lose an exit wakeup.
    pub state: Mutex<ProcessState>,
    /// Threads blocked in `PROC_WAIT` on this process.
    pub waiters: WaitQueue,
    /// Visible scheme names (per-process namespace).
    pub namespace: Mutex<Namespace>,
    /// Per-process root, normalized absolute and without a trailing slash (`"/"` is unrooted).
    pub root: Mutex<String>,
    /// Scheme names registered by this process.
    pub schemes: Mutex<alloc::vec::Vec<Arc<SchemeServer>>>,
    /// Packets waiting for this process's `RECV`.
    pub scheme_queue: Mutex<VecDeque<Shared<PendingRequest>>>,
    /// Server threads blocked in `RECV`.
    pub scheme_waiters: WaitQueue,
    /// Requests received by this process and not yet replied to.
    pub active_requests: Mutex<alloc::vec::Vec<Shared<PendingRequest>>>,
    /// Requests this process is waiting for as a client.
    pub client_requests: Mutex<alloc::vec::Vec<Shared<PendingRequest>>>,
    /// Capture-window slots owned by this process as a server.
    ///
    /// `CaptureSlots` holds a fixed 1056-byte slot bitmap. `Process` is built as a large stack
    /// temporary in the create path, so the table is boxed: FreeBSD keeps the equivalent
    /// per-process state in the heap-allocated `struct proc` (`proc_alloc`), never on the
    /// syscall-entry stack.
    pub capture_slots: Mutex<Box<CaptureSlots>>,
    /// Syscall personality and optional Linux trap handler (S41).
    pub personality: Mutex<PersonalityState>,
    /// Signals queued for this process.
    pub pending_signals: Mutex<VecDeque<PendingSignal>>,
    /// Per-process handler dispositions (C19 `sigaction`).
    pub sigacts: Mutex<SigActs>,
    /// Signal state a forked child's first thread inherits.
    ///
    /// FreeBSD `fork1` copies the new process's `p_sigacts` and the forking thread's
    /// `td_sigmask`/`td_sigstk`. Raven creates the child's first thread later from the parent
    /// (`PROC_FORK` + `THREAD_CREATE`), so the per-thread part is carried here and consumed by
    /// that thread's creation. New threads in a process that was not forked do not see it.
    pub fork_signal: Mutex<Option<ForkSignalState>>,
    /// Single retirement owner and deferred exit. Registers stay on the owner's syscall stack.
    pub(crate) pending_exec: Mutex<exec::Transition>,
    /// True once an exec has replaced this process image; a child then refuses `setpgid`.
    pub exec_done: AtomicBool,
    /// Execution authority sealed by a successful `PROC_EXEC_CRED` credential transition.
    ///
    /// `null` for ordinary processes and for a transition that applied no set-ID bit. The
    /// authority is published once (`Release`) before the first thread is admitted and is never
    /// replaced; the field is a raw pointer to keep the create-path [`Process`] value inside its
    /// 1536-byte stack budget, and `Drop` frees the allocation.
    pub exec_authority: AtomicPtr<ExecAuthority>,
    /// Threads blocked in `PROC_SIGRECV`.
    pub signal_waiters: WaitQueue,
    /// Parents blocked in `PROC_WAIT_EX` on this process's children.
    pub child_waiters: WaitQueue,
    /// Non-zero stop signal while the process is stopped.
    pub stop_signal: AtomicU32,
    /// True when the current stop was already reported to a waiter.
    pub stop_reported: AtomicBool,
    /// True when a stopped process continued and that event is not reported yet.
    pub continued: AtomicBool,
    /// True after `PROC_WAIT_EX` reaped the exit status.
    pub reaped: AtomicBool,
    /// Soft/hard resource limits.
    pub limits: Mutex<[Rlimit; RLIMIT_COUNT]>,
    /// Process start time in nanoseconds.
    pub start_ns: u64,
    /// Last syscall number entered by a thread of this process (K391 diagnostic).
    pub last_syscall: AtomicU64,
    /// User PC at the last syscall entry of this process (K391 diagnostic).
    pub last_pc: AtomicU64,
    /// Blocking token of the last blocked thread of this process (K391 diagnostic).
    pub wait_object: AtomicU64,
    /// Number of threads of this process currently inside a syscall (K391 diagnostic).
    pub in_syscall: AtomicU32,
    /// Last scheme request id this process submitted as a client (K391 diagnostic).
    pub last_submit_id: AtomicU64,
    /// Last scheme request id this process received as a server (K391 diagnostic).
    pub last_recv_id: AtomicU64,
    /// Last scheme request id this process replied to as a server (K391 diagnostic).
    pub last_send_id: AtomicU64,
    /// Wakeups that removed a waiter without enqueueing the thread (K391 diagnostic).
    pub wake_fail: AtomicU32,
    /// Packed `(reason, cpu, thread_state)` of the last failed wake (K391 diagnostic).
    pub wake_fail_detail: AtomicU64,
    /// Wakeups that found the thread still running and set `pending_wake` (K391 diagnostic).
    pub wake_pending: AtomicU32,
    /// CPU that received the last successful wakeup, or `u32::MAX` once it resumed (K391).
    pub wake_last_cpu: AtomicU32,
    /// Accumulated kernel/syscall time.
    pub system_ns: AtomicU64,
    /// Accumulated user time (not sampled yet; zero).
    pub user_ns: AtomicU64,
    /// Accumulated reaped-child kernel time.
    pub child_system_ns: AtomicU64,
    /// Accumulated reaped-child user time.
    pub child_user_ns: AtomicU64,
    /// Maximum resident user pages observed for this process, in bytes.
    pub maxrss_bytes: AtomicU64,
    /// Maximum resident user pages of any reaped child, in bytes.
    pub child_maxrss_bytes: AtomicU64,
    /// Fault and context-switch counters reported by `getrusage(2)`.
    pub usage: alloc::boxed::Box<UsageCounters>,
}

impl Process {
    /// The process file-creation mask (`p_pd->pd_cmask`).
    pub fn umask(&self) -> u32 {
        self.umask.load(Ordering::Acquire)
    }

    /// Swap the mask and return the previous value, limited to `ALLPERMS`.
    ///
    /// FreeBSD `sys_umask` takes the exclusive `PWDDESC` lock for the read-and-write pair; a
    /// single atomic exchange gives the same result without a second lock on the syscall path.
    pub fn swap_umask(&self, mask: u32) -> u32 {
        self.umask
            .swap(raven_abi::types::umask::normalize(mask), Ordering::AcqRel)
    }

    /// The byte-exact process break (the end of the heap).
    #[allow(
        dead_code,
        reason = "query side of the kernel break mechanism; the user syscall is a separate \
                  reviewer-controlled integration ticket (K657)"
    )]
    pub fn program_break(&self) -> u64 {
        self.program_break.lock().current()
    }

    /// Move the process break to `requested` and return the previous break.
    ///
    /// Port of NetBSD `sys_obreak`: the plan is validated against the initial break,
    /// `RLIMIT_DATA` and the user range, the address space applies the whole mapping, and only
    /// a successful mapping commits the new break, so a failed growth leaves the break
    /// unchanged. A shrink's deferred TLB shootdown and frame release runs after the
    /// address-space lock is dropped.
    #[allow(
        dead_code,
        reason = "setter of the kernel break mechanism; the user syscall is a separate \
                  reviewer-controlled integration ticket (K657)"
    )]
    pub fn set_program_break(&self, requested: u64) -> Result<u64, Errno> {
        let data_limit = self
            .limits
            .lock()
            .get(status::RLIMIT_DATA)
            .map_or(u64::MAX, |limit| limit.cur);
        let mut state = self.program_break.lock();
        let change = state.plan(requested, data_limit)?;
        let deferred = {
            let mut slot = self.address_space.lock();
            let space = slot.as_mut().ok_or(Errno::ESRCH)?;
            space.set_break(change)?
        };
        state.commit(change);
        drop(state);
        if let Some(deferred) = deferred {
            let _ = deferred.finish();
        }
        Ok(change.previous())
    }

    /// Reset the break for a replaced image (`PROC_EXEC`).
    pub fn reset_program_break(&self, image_end: u64) {
        self.program_break.lock().reset(image_end);
    }

    /// Resident user pages for this process, in bytes, from the page tables.
    ///
    /// `UserAddressSpace::mapped_pages` walks the VMA tree and counts present 4 KiB leaves; it
    /// includes the initfs and memory-object mappings, so this is resident user memory, not
    /// private RSS. Zero for the kernel process or after the address space is released.
    pub fn resident_rss_bytes(&self) -> u64 {
        let mut slot = self.address_space.lock();
        slot.as_mut()
            .map_or(0, |space| space.mapped_pages().saturating_mul(PAGE))
    }

    /// Fold the current resident bytes into the process's `maxrss` high-water mark.
    pub fn update_maxrss(&self) {
        let rss = self.resident_rss_bytes();
        self.maxrss_bytes.fetch_max(rss, Ordering::AcqRel);
    }
}

/// Per-process syscall personality and Linux handler handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PersonalityState {
    /// Native or Linux dispatch.
    pub personality: raven_abi::types::Personality,
    /// Handler handle in this process's table, when personality is Linux.
    pub handler: Option<Handle>,
}

impl PersonalityState {
    /// Native process with no handler.
    pub const fn native() -> Self {
        Self {
            personality: raven_abi::types::Personality::Native,
            handler: None,
        }
    }
}

/// Why the first process could not be created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessError {
    /// No parsed initfs with the requested init path.
    NoInit,
    /// ELF validation failed.
    Elf(ElfError),
    /// Page mapping failed.
    Map(MapError),
    /// No frame was available.
    OutOfFrames,
    /// Handle insertion failed.
    Handle(Errno),
    /// The argv/envp strings exceed `ARG_MAX` or the stack block.
    ArgTooLong,
    /// A virtual address was not canonical or an arithmetic operation overflowed.
    BadAddress,
    /// The ELF declared an interpreter.
    Interpreter,
    /// Scheduler setup failed.
    Sched(Errno),
}

impl fmt::Display for ProcessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProcessError::NoInit => f.write_str("no initfs /init image"),
            ProcessError::Elf(error) => write!(f, "invalid init ELF: {error}"),
            ProcessError::Map(error) => write!(f, "user mapping failed: {error}"),
            ProcessError::OutOfFrames => f.write_str("out of frames for the init process"),
            ProcessError::Handle(error) => write!(f, "handle setup failed: {error:?}"),
            ProcessError::ArgTooLong => f.write_str("argument list too long"),
            ProcessError::BadAddress => f.write_str("invalid user address"),
            ProcessError::Interpreter => f.write_str("init ELF has a PT_INTERP"),
            ProcessError::Sched(error) => write!(f, "scheduler setup failed: {error:?}"),
        }
    }
}

/// The current process, if one has been started.
pub fn current() -> Option<Arc<Process>> {
    crate::sched::current_process()
}

/// Register a live process in the pid registry.
pub fn register_pid(process: &Arc<Process>) {
    note_process_weak(process);
    let ids = *process.ids.lock();
    PID_REGISTRY
        .lock()
        .insert(process.id, Arc::downgrade(process));
    PROCESS_INDEX.lock().insert(process.id, &ids);
}

/// Remove a process from the pid registry at teardown.
pub fn unregister_pid(id: u64) {
    let entry = {
        let registry = PID_REGISTRY.lock();
        registry.get(&id).and_then(Weak::upgrade)
    };
    if let Some(process) = entry {
        let ids = *process.ids.lock();
        PROCESS_INDEX.lock().remove(id, &ids);
    }
    let _ = PID_REGISTRY.lock().remove(&id);
}

/// Look up a live process by pid. A stale weak entry is removed and reported as unknown.
pub fn lookup_pid(pid: u64) -> Option<Arc<Process>> {
    let mut registry = PID_REGISTRY.lock();
    let upgraded = registry.get(&pid).and_then(Weak::upgrade);
    if upgraded.is_none() {
        let _ = registry.remove(&pid);
    }
    upgraded
}

/// Snapshot every currently live process.
///
/// The wait/signal scans use this instead of holding the registry lock while
/// taking process locks. Exited zombies stay in the registry until reaped.
pub fn processes() -> alloc::vec::Vec<Arc<Process>> {
    PID_REGISTRY
        .lock()
        .values()
        .filter_map(Weak::upgrade)
        .collect()
}

/// Copy a bounded page of live registry IDs in ascending order.
pub fn list_pids_after(after: u32, out: &mut [u32]) -> usize {
    use core::ops::Bound::{Excluded, Unbounded};

    let registry = PID_REGISTRY.lock();
    let ids = registry
        .range((Excluded(u64::from(after)), Unbounded))
        .filter(|(_, weak)| weak.strong_count() != 0)
        .map_while(|(&pid, _)| u32::try_from(pid).ok());
    out.iter_mut()
        .zip(ids)
        .map(|(slot, pid)| *slot = pid)
        .count()
}

/// Most recently allocated PID, for the procfs load average record.
pub fn last_allocated_pid() -> u64 {
    NEXT_ID.load(Ordering::Relaxed).saturating_sub(1)
}

/// Non-blocking [`processes`] for the metrics-thread census.
pub fn processes_try() -> Option<alloc::vec::Vec<Arc<Process>>> {
    let registry = PID_REGISTRY.try_lock()?;
    Some(registry.values().filter_map(Weak::upgrade).collect())
}

/// Count live processes and their live threads without allocating or taking process locks.
#[cfg_attr(
    target_arch = "aarch64",
    allow(
        dead_code,
        reason = "the K449 metrics sampler is started only on x86_64"
    )
)]
pub fn live_totals() -> (usize, u32) {
    let registry = PID_REGISTRY.lock();
    let mut procs = 0usize;
    let mut threads = 0u32;
    for weak in registry.values() {
        if let Some(process) = weak.upgrade() {
            procs = procs.saturating_add(1);
            threads = threads.saturating_add(process.threads.load(Ordering::Relaxed));
        }
    }
    (procs, threads)
}

/// K449 diagnostic: exited processes still retained for `PROC_WAIT`.
#[cfg_attr(
    target_arch = "aarch64",
    allow(
        dead_code,
        reason = "the K449 metrics sampler is started only on x86_64"
    )
)]
pub fn zombie_count() -> usize {
    ZOMBIES.lock().len()
}

/// Print the process-local wait/reparent/release counters at exit (S911 evidence).
fn wait_evidence(process: &Process) {
    if !wait_evidence_enabled() {
        return;
    }
    let probe = WAIT_PROBES.lock().remove(&process.id).unwrap_or_default();
    kprintln!(
        "s911: exit pid={} allocations={} examined={} release={} reparent={}",
        process.id,
        probe.allocations,
        probe.examined,
        probe.release,
        probe.reparent
    );
}

/// Live waiters on the process-owned queues (S36 timeout-retention diagnostic).
pub fn wait_queue_len() -> usize {
    let mut total = 0usize;
    for process in processes() {
        total = total.saturating_add(process.waiters.len());
        total = total.saturating_add(process.scheme_waiters.len());
        total = total.saturating_add(process.signal_waiters.len());
        total = total.saturating_add(process.child_waiters.len());
    }
    total
}

/// Dead Threads still reachable from a process's weak live-thread list (S36 diagnostic).
pub fn dead_live_threads() -> usize {
    let mut total = 0usize;
    for process in processes() {
        let threads = process.threads_live.lock();
        for weak in threads.iter() {
            if let Some(thread) = weak.upgrade()
                && thread.state() == crate::sched::thread::ThreadState::Dead
            {
                total = total.saturating_add(1);
            }
        }
    }
    total
}

/// True when at least one live process is in `pgid` inside `sid`.
pub fn group_in_session(pgid: u64, sid: u64) -> bool {
    group_pids(pgid)
        .into_iter()
        .filter_map(lookup_pid)
        .any(|process| {
            let ids = *process.ids.lock();
            ids.pgid == pgid && ids.sid == sid
        })
}

/// Create the kernel process that owns kernel threads.
pub fn new_kernel_process() -> Result<Arc<Process>, Errno> {
    note_process_created();
    Ok(Arc::new(Process {
        dtrace_role: core::sync::atomic::AtomicU8::new(0),
        id: 0,
        ids: Mutex::new(ProcessIds::kernel()),
        umask: AtomicU32::new(raven_abi::types::umask::CMASK),
        path: String::from("/kernel"),
        command: Mutex::new(String::from("/kernel")),
        #[cfg(feature = "boot-modules")]
        exec_metadata: Mutex::new(crate::module::exec_metadata::ExecMetadata::try_new(
            b"/kernel",
            &[],
        )?),
        #[cfg(feature = "boot-modules")]
        module_helper: AtomicPtr::new(core::ptr::null_mut()),
        nice: AtomicI32::new(0),
        ctty: Mutex::new(None),
        address_space: Mutex::new(None),
        program_break: Mutex::new(ProgramBreak::empty()),
        handles: Mutex::new(HandleTable::new()),
        exit_code: AtomicI32::new(0),
        threads: AtomicU32::new(0),
        threads_live: Mutex::new(Vec::new()),
        exiting: AtomicBool::new(false),
        torn_down: AtomicBool::new(false),
        exit_ready: AtomicBool::new(false),
        timer_count: Arc::new(AtomicU32::new(0)),
        dma_bytes: Arc::new(AtomicU64::new(0)),
        state: Mutex::new(ProcessState::Running),
        waiters: WaitQueue::new(),
        namespace: Mutex::new(Namespace::root()),
        root: Mutex::new(String::from("/")),
        schemes: Mutex::new(alloc::vec::Vec::new()),
        scheme_queue: Mutex::new(VecDeque::new()),
        scheme_waiters: WaitQueue::new(),
        active_requests: Mutex::new(alloc::vec::Vec::new()),
        client_requests: Mutex::new(alloc::vec::Vec::new()),
        capture_slots: Mutex::new(Box::new(CaptureSlots::new())),
        personality: Mutex::new(PersonalityState::native()),
        pending_signals: Mutex::new(VecDeque::new()),
        sigacts: Mutex::new(SigActs::new()),
        fork_signal: Mutex::new(None),
        pending_exec: Mutex::new(exec::Transition::Idle),
        exec_done: AtomicBool::new(false),
        exec_authority: AtomicPtr::new(core::ptr::null_mut()),
        signal_waiters: WaitQueue::new(),
        child_waiters: WaitQueue::new(),
        stop_signal: AtomicU32::new(0),
        stop_reported: AtomicBool::new(false),
        continued: AtomicBool::new(false),
        reaped: AtomicBool::new(false),
        limits: Mutex::new(default_limits()),
        start_ns: 0,
        last_syscall: AtomicU64::new(0),
        last_pc: AtomicU64::new(0),
        wait_object: AtomicU64::new(0),
        in_syscall: AtomicU32::new(0),
        last_submit_id: AtomicU64::new(0),
        last_recv_id: AtomicU64::new(0),
        last_send_id: AtomicU64::new(0),
        wake_fail: AtomicU32::new(0),
        wake_fail_detail: AtomicU64::new(0),
        wake_pending: AtomicU32::new(0),
        wake_last_cpu: AtomicU32::new(u32::MAX),
        system_ns: AtomicU64::new(0),
        user_ns: AtomicU64::new(0),
        child_system_ns: AtomicU64::new(0),
        child_user_ns: AtomicU64::new(0),
        maxrss_bytes: AtomicU64::new(0),
        child_maxrss_bytes: AtomicU64::new(0),
        usage: alloc::boxed::Box::new(UsageCounters::new()),
    }))
}

/// Create an empty process for `PROC_CREATE`, with the well-known handles installed.
pub fn new_empty_process() -> Result<Arc<Process>, Errno> {
    let address_space = AddressSpace::new().map_err(|_| Errno::ENOMEM)?;
    let (namespace, root, ids, umask, limits) = if let Some(parent) = current() {
        let snapshot = parent.namespace.lock().clone();
        let root = parent.root.lock().clone();
        let ids = ProcessIds::inherited(&parent.ids.lock(), parent.id);
        // FreeBSD `pdcopy` (`sys/kern/kern_descrip.c`): a new descriptor set starts at `CMASK`
        // and then takes the parent's `pd_cmask`, so both `PROC_CREATE` and `PROC_FORK` inherit.
        let umask = parent.umask();
        let limits = *parent.limits.lock();
        (
            snapshot.child_snapshot(&ipc::registry::names()),
            root,
            ids,
            umask,
            limits,
        )
    } else {
        (
            Namespace::root(),
            String::from("/"),
            ProcessIds::kernel(),
            raven_abi::types::umask::CMASK,
            default_limits(),
        )
    };
    note_process_created();
    // C19: every address space owns the kernel sigcode page from creation. A userspace spawner
    // maps its own image and top-of-user-space stack; this page sits below the randomized kernel
    // stack window, so the two mappings can never share a page. `build_stack` and the lazy
    // `ensure_sigcode_page` path then find the VMA already present.
    let mut user_address_space = UserAddressSpace::new(address_space);
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    install_sigcode(&mut user_address_space).map_err(|_| Errno::ENOMEM)?;
    let process = Arc::new(Process {
        dtrace_role: core::sync::atomic::AtomicU8::new(0),
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        ids: Mutex::new(ids),
        umask: AtomicU32::new(umask),
        path: String::from("child"),
        command: Mutex::new(String::from("child")),
        #[cfg(feature = "boot-modules")]
        exec_metadata: Mutex::new(crate::module::exec_metadata::ExecMetadata::try_new(
            b"child",
            &[],
        )?),
        #[cfg(feature = "boot-modules")]
        module_helper: AtomicPtr::new(core::ptr::null_mut()),
        nice: AtomicI32::new(0),
        ctty: Mutex::new(None),
        address_space: Mutex::new(Some(user_address_space)),
        program_break: Mutex::new(ProgramBreak::empty()),
        handles: Mutex::new(HandleTable::new()),
        exit_code: AtomicI32::new(0),
        threads: AtomicU32::new(0),
        threads_live: Mutex::new(Vec::new()),
        exiting: AtomicBool::new(false),
        torn_down: AtomicBool::new(false),
        exit_ready: AtomicBool::new(false),
        timer_count: Arc::new(AtomicU32::new(0)),
        dma_bytes: Arc::new(AtomicU64::new(0)),
        state: Mutex::new(ProcessState::Created),
        waiters: WaitQueue::new(),
        namespace: Mutex::new(namespace),
        root: Mutex::new(root),
        schemes: Mutex::new(alloc::vec::Vec::new()),
        scheme_queue: Mutex::new(VecDeque::new()),
        scheme_waiters: WaitQueue::new(),
        active_requests: Mutex::new(alloc::vec::Vec::new()),
        client_requests: Mutex::new(alloc::vec::Vec::new()),
        capture_slots: Mutex::new(Box::new(CaptureSlots::new())),
        personality: Mutex::new(PersonalityState::native()),
        pending_signals: Mutex::new(VecDeque::new()),
        sigacts: Mutex::new(SigActs::new()),
        fork_signal: Mutex::new(None),
        pending_exec: Mutex::new(exec::Transition::Idle),
        exec_done: AtomicBool::new(false),
        exec_authority: AtomicPtr::new(core::ptr::null_mut()),
        signal_waiters: WaitQueue::new(),
        child_waiters: WaitQueue::new(),
        stop_signal: AtomicU32::new(0),
        stop_reported: AtomicBool::new(false),
        continued: AtomicBool::new(false),
        reaped: AtomicBool::new(false),
        limits: Mutex::new(limits),
        start_ns: crate::time::now_ns(),
        last_syscall: AtomicU64::new(0),
        last_pc: AtomicU64::new(0),
        wait_object: AtomicU64::new(0),
        in_syscall: AtomicU32::new(0),
        last_submit_id: AtomicU64::new(0),
        last_recv_id: AtomicU64::new(0),
        last_send_id: AtomicU64::new(0),
        wake_fail: AtomicU32::new(0),
        wake_fail_detail: AtomicU64::new(0),
        wake_pending: AtomicU32::new(0),
        wake_last_cpu: AtomicU32::new(u32::MAX),
        system_ns: AtomicU64::new(0),
        user_ns: AtomicU64::new(0),
        child_system_ns: AtomicU64::new(0),
        child_user_ns: AtomicU64::new(0),
        maxrss_bytes: AtomicU64::new(0),
        child_maxrss_bytes: AtomicU64::new(0),
        usage: alloc::boxed::Box::new(UsageCounters::new()),
    });
    handle::install_initial(&mut process.handles.lock(), &process, false)?;
    register_pid(&process);
    Ok(process)
}

/// Build the forked child's `Process` object in a callee frame.
///
/// `Process` is a multi-kilobyte value and the kernel stack is small. Keeping its construction
/// temporary in this `#[inline(never)]` callee means [`new_forked_process`] runs the address-space
/// clone, the handle copy and the signal seed with the construction frame already popped. The
/// aarch64 fork path overflowed its 7-page kernel stack when the temporary shared that frame.
#[inline(never)]
fn build_forked_process(
    source: &Arc<Process>,
    address_space: AddressSpace,
) -> Result<Arc<Process>, Errno> {
    let personality = *source.personality.lock();
    let ids = ProcessIds::inherited(&source.ids.lock(), source.id);
    let limits = *source.limits.lock();
    let root = source.root.lock().clone();
    note_process_created();
    let child = Arc::new(Process {
        dtrace_role: core::sync::atomic::AtomicU8::new(0),
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        ids: Mutex::new(ids),
        umask: AtomicU32::new(source.umask()),
        path: source.path.clone(),
        command: Mutex::new(source.command.lock().clone()),
        #[cfg(feature = "boot-modules")]
        exec_metadata: Mutex::new(source.exec_metadata.lock().try_clone()?),
        #[cfg(feature = "boot-modules")]
        module_helper: AtomicPtr::new(core::ptr::null_mut()),
        nice: AtomicI32::new(source.nice()),
        ctty: Mutex::new(source.ctty.lock().clone()),
        address_space: Mutex::new(Some(UserAddressSpace::new(address_space))),
        program_break: Mutex::new(*source.program_break.lock()),
        handles: Mutex::new(HandleTable::new()),
        exit_code: AtomicI32::new(0),
        threads: AtomicU32::new(0),
        threads_live: Mutex::new(Vec::new()),
        exiting: AtomicBool::new(false),
        torn_down: AtomicBool::new(false),
        exit_ready: AtomicBool::new(false),
        timer_count: Arc::new(AtomicU32::new(0)),
        dma_bytes: Arc::new(AtomicU64::new(0)),
        state: Mutex::new(ProcessState::Created),
        waiters: WaitQueue::new(),
        namespace: Mutex::new(Namespace::root()),
        root: Mutex::new(root),
        schemes: Mutex::new(alloc::vec::Vec::new()),
        scheme_queue: Mutex::new(VecDeque::new()),
        scheme_waiters: WaitQueue::new(),
        active_requests: Mutex::new(alloc::vec::Vec::new()),
        client_requests: Mutex::new(alloc::vec::Vec::new()),
        capture_slots: Mutex::new(Box::new(CaptureSlots::new())),
        personality: Mutex::new(personality),
        pending_signals: Mutex::new(VecDeque::new()),
        sigacts: Mutex::new((*source.sigacts.lock()).clone()),
        fork_signal: Mutex::new(None),
        pending_exec: Mutex::new(exec::Transition::Idle),
        exec_done: AtomicBool::new(false),
        exec_authority: AtomicPtr::new(core::ptr::null_mut()),
        signal_waiters: WaitQueue::new(),
        child_waiters: WaitQueue::new(),
        stop_signal: AtomicU32::new(0),
        stop_reported: AtomicBool::new(false),
        continued: AtomicBool::new(false),
        reaped: AtomicBool::new(false),
        limits: Mutex::new(limits),
        start_ns: crate::time::now_ns(),
        last_syscall: AtomicU64::new(0),
        last_pc: AtomicU64::new(0),
        wait_object: AtomicU64::new(0),
        in_syscall: AtomicU32::new(0),
        last_submit_id: AtomicU64::new(0),
        last_recv_id: AtomicU64::new(0),
        last_send_id: AtomicU64::new(0),
        wake_fail: AtomicU32::new(0),
        wake_fail_detail: AtomicU64::new(0),
        wake_pending: AtomicU32::new(0),
        wake_last_cpu: AtomicU32::new(u32::MAX),
        system_ns: AtomicU64::new(0),
        user_ns: AtomicU64::new(0),
        child_system_ns: AtomicU64::new(0),
        child_user_ns: AtomicU64::new(0),
        maxrss_bytes: AtomicU64::new(0),
        child_maxrss_bytes: AtomicU64::new(0),
        usage: alloc::boxed::Box::new(UsageCounters::new()),
    });
    anchors::inherit(source.id, child.id);
    Ok(child)
}

/// Deterministic alias-lifecycle qtest barrier at the fork address-space release boundary.
///
/// The fixture maps a control page at a fixed address; the parent worker waits for state 1,
/// unmaps the inherited file range, then acknowledges. This hook is boot-token gated and bounded.
fn alias_fork_hold() {
    const CONTROL_VA: u64 = 0x6700_0000;
    static ARMED: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
    let armed = match ARMED.load(Ordering::Acquire) {
        1 => false,
        2 => true,
        _ => {
            let armed = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "alias-fork-hold");
            ARMED.store(if armed { 2 } else { 1 }, Ordering::Release);
            armed
        }
    };
    if !armed {
        return;
    }
    let Ok(state) = raven_usercopy::UserSlice::new(CONTROL_VA, 4) else {
        return;
    };
    if crate::usercopy::copy_to_user(state, &1u32.to_le_bytes()).is_err() {
        return;
    }
    crate::log::marker_line(format_args!("alias-fork: clone held"));
    let flags = crate::sync::disable_interrupts();
    // SAFETY: the exception vectors and timer are installed before init starts. The fixture's
    // worker needs the TLB acknowledgement interrupt while this fork waits.
    unsafe { crate::sync::enable_interrupts() };
    let mut released = false;
    for _ in 0..100_000_000u64 {
        let Ok(release) = raven_usercopy::UserSlice::new(CONTROL_VA + 4, 4) else {
            break;
        };
        let mut bytes = [0u8; 4];
        if crate::usercopy::copy_from_user(&mut bytes, release).is_ok()
            && u32::from_le_bytes(bytes) != 0
        {
            released = true;
            break;
        }
        crate::sched::yield_now();
    }
    crate::sync::restore_interrupts(flags);
    if released {
        crate::log::marker_line(format_args!("alias-fork: clone released"));
    } else {
        crate::log::marker_line(format_args!("alias-fork: clone hold expired"));
    }
}

/// Create an unstarted child whose address space is a COW clone of `source`.
///
/// The handle table is forked with `HandleTable::fork_into`, so indices, generations, rights,
/// retired slots and lineage nodes are preserved; the source's self-process handle is rewritten
/// to the child. `NOFORK` mappings are absent and their verifiable object handles are closed in
/// the child. The namespace and personality are copied. No thread is created.
pub fn new_forked_process(source: &Arc<Process>) -> Result<Arc<Process>, Errno> {
    let _lifecycle = crate::memory::uspace::backing_lifecycle();
    let address_space = AddressSpace::new().map_err(|_| Errno::ENOMEM)?;
    let child = build_forked_process(source, address_space)?;

    let (parent_root, parent_lease, parent_flushes, child_aliases, clone_result) = {
        let mut source_space = source.address_space.lock();
        let source_space = source_space.as_mut().ok_or(Errno::ESRCH)?;
        let parent_root = source_space.root().0;
        let parent_lease = crate::memory::root_lifecycle::ROOT_LIFECYCLE
            .lease_root(parent_root, source_space.root_incarnation())
            .ok_or(Errno::ENOMEM)?;
        let mut child_space = child.address_space.lock();
        let child_space = child_space.as_mut().ok_or(Errno::ESRCH)?;
        let mut parent_flushes = Vec::new();
        let mut child_aliases = None;
        let clone_result = child_space
            .fork_clone_from(source_space, &mut parent_flushes)
            .and_then(|()| {
                // A fork of a userspace-spawned image may predate its first caught signal; the
                // child still owns the C19 page from creation, exactly like `PROC_CREATE`.
                #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
                if child_space.vmas().find(SIGCODE_BASE).is_none() {
                    install_sigcode(child_space).map_err(|_| Errno::ENOMEM)?;
                }
                child_aliases = Some(child_space.alias_snapshot()?);
                Ok(())
            });
        (
            parent_root,
            parent_lease,
            parent_flushes,
            child_aliases,
            clone_result,
        )
    };
    // Both address-space locks are released. Parent write-protection must be published before
    // returning a child whose mappings share the same frames; a faulting sibling could otherwise
    // spin on the source lock with interrupts masked and never acknowledge these shootdowns.
    let mut flush_completed = true;
    for (start, len) in parent_flushes {
        if !crate::sched::smp::shootdown::flush_range_for_root(parent_root, start, len) {
            flush_completed = false;
        }
    }
    drop(parent_lease);
    clone_result?;
    if !flush_completed {
        return Err(Errno::EAGAIN);
    }
    let child_aliases = child_aliases.ok_or(Errno::EIO)?;
    alias_fork_hold();

    // FreeBSD `fork1` gives the child its parent's `p_sigacts` (above) and copies the forking
    // thread's `td_sigmask`/`td_sigstk`. Raven starts the child's first thread later, so the
    // per-thread half waits here until that `THREAD_CREATE`.
    let forking_thread = crate::sched::current_thread()
        .filter(|thread| Arc::ptr_eq(&thread.process, source))
        .or_else(|| source.threads_live.lock().iter().find_map(Weak::upgrade));
    if let Some(thread) = forking_thread {
        *child.fork_signal.lock() = Some(ForkSignalState {
            mask: thread.sig_blocked.load(Ordering::Acquire),
            alt_sp: thread.sig_alt_sp.load(Ordering::Acquire),
            alt_size: thread.sig_alt_size.load(Ordering::Acquire),
            alt_flags: thread.sig_alt_flags.load(Ordering::Acquire),
        });
    }

    let (nofork, inherited) = {
        let source_space = source.address_space.lock();
        let source_space = source_space.as_ref().ok_or(Errno::ESRCH)?;
        (
            source_space.nofork_handles(),
            source_space.inherited_handles(),
        )
    };
    // Reserve and publish under the backing lifecycle guard before cloning the handle table.
    // After cloning it can hold the child's self-reference and counted pager client handles.
    crate::memory::uspace::publish_mem_aliases(child.id, child_aliases)?;
    {
        let source_table = source.handles.lock();
        let mut child_table = child.handles.lock();
        let result = child_table.fork_into(&source_table, |object| {
            Ok(match object {
                Object::Process(process) if Arc::ptr_eq(process, source) => {
                    Object::Process(Arc::clone(&child))
                }
                other => other.clone(),
            })
        });
        if let Err(error) = result {
            crate::memory::uspace::forget_mem_aliases(child.id);
            return Err(error);
        }
        for entry in nofork {
            if inherited.contains(&entry.handle) {
                continue;
            }
            let matches = match entry.object {
                Some(id) => matches!(
                    source_table.get(Handle(entry.handle), raven_abi::types::Rights::NONE),
                    Ok(Object::Memory(object)) | Ok(Object::BootBlob(object)) if object.id() == id
                ),
                None => false,
            };
            if matches {
                let _ = child_table.close(Handle(entry.handle));
            }
        }
        // The child keeps its own copies of pager client handles. Count them after the nofork
        // removals so the child's close/teardown balances exactly the handles it still owns.
        child_table.for_each_live(|_, object, _, _| {
            if let Object::Memory(memory) = object
                && memory.has_release()
                && !memory.is_pager(&child)
            {
                memory.add_client_ref();
            }
        });
    }
    *child.namespace.lock() = source.namespace.lock().fork_snapshot();
    child.inherit_exec_authority(source);
    #[cfg(feature = "boot-modules")]
    crate::module::process_hooks::fork(source, &child);
    register_pid(&child);
    Ok(child)
}

/// Deliver one signal with POSIX job-control semantics.
pub fn deliver_signal(target: &Arc<Process>, signo: u32, sender: u64) -> Result<(), Errno> {
    deliver_signal_info(target, signo, sender, SI_USER_CODE, 0, 0)
}

/// Deliver one signal with an explicit `siginfo_t` payload.
///
/// The stop/continue bookkeeping is identical to [`deliver_signal`]; only the queued record
/// differs. `PROC_SIGQUEUE` uses `SI_QUEUE` plus the sender uid and the `sigval` payload.
pub fn deliver_signal_info(
    target: &Arc<Process>,
    signo: u32,
    sender: u64,
    code: u32,
    uid: u32,
    value: u64,
) -> Result<(), Errno> {
    if status::is_stop_signal(signo) {
        if target.stop_signal.swap(signo, Ordering::AcqRel) == 0 {
            target.stop_reported.store(false, Ordering::Release);
        }
        notify_parent(target, false);
        return Ok(());
    }
    if signo == status::SIGCONT {
        if target.stop_signal.swap(0, Ordering::AcqRel) != 0 {
            target.continued.store(true, Ordering::Release);
            target.stop_reported.store(false, Ordering::Release);
        }
        target.queue_signal_info(status::SIGCONT, sender, code, uid, value);
        notify_parent(target, false);
        return Ok(());
    }
    target.queue_signal_info(signo, sender, code, uid, value);
    Ok(())
}

/// Deliver one signal to every live process in `pgid`.
pub fn signal_group(pgid: u64, signo: u32, sender: u64) -> usize {
    let members = group_processes(pgid);
    if let Some(caller) = lookup_pid(sender) {
        caller.note_wait_scan(1, u32::try_from(members.len()).unwrap_or(u32::MAX));
    }
    let mut count = 0usize;
    for process in members {
        let _ = deliver_signal(&process, signo, sender);
        count = count.saturating_add(1);
    }
    count
}

/// True when the process group has no parent in a different group in the same session.
pub fn group_orphaned(pgid: u64, sid: u64) -> bool {
    let members: Vec<Arc<Process>> = group_pids(pgid)
        .into_iter()
        .filter_map(lookup_pid)
        .filter(|process| {
            let state = *process.state.lock();
            let ids = *process.ids.lock();
            state != ProcessState::Exited && ids.pgid == pgid && ids.sid == sid
        })
        .collect();
    if members.is_empty() {
        return true;
    }
    for member in members {
        let ppid = member.ids.lock().ppid;
        if let Some(parent) = lookup_pid(ppid) {
            let parent_ids = *parent.ids.lock();
            if parent_ids.sid == sid && parent_ids.pgid != pgid {
                return false;
            }
        }
    }
    true
}

impl Process {
    /// The POSIX nice value (`-20..19`).
    pub fn nice(&self) -> i32 {
        self.nice.load(Ordering::Acquire)
    }

    /// Store the POSIX nice value; callers clamp it with [`priority::clamp_nice`].
    pub fn set_nice(&self, nice: i32) {
        self.nice.store(nice, Ordering::Release);
    }

    /// Record the candidate-list allocations and entries one wait or signal examined.
    pub fn note_wait_scan(&self, allocations: u32, examined: u32) {
        update_wait_probe(self.id, |probe| {
            probe.allocations = probe.allocations.saturating_add(allocations);
            probe.examined = probe.examined.saturating_add(examined);
        });
    }

    /// Record how many session members the exit path examined.
    pub fn note_release_examined(&self, examined: u32) {
        update_wait_probe(self.id, |probe| {
            probe.release = probe.release.saturating_add(examined);
        });
    }

    /// Record how many children the reparent walk examined.
    pub fn note_reparent_examined(&self, examined: u32) {
        update_wait_probe(self.id, |probe| {
            probe.reparent = probe.reparent.saturating_add(examined);
        });
    }

    /// Account for one new thread.
    pub fn thread_started(&self) {
        self.threads.fetch_add(1, Ordering::AcqRel);
    }

    /// True when a credential transition sealed this process's construction authority.
    pub fn is_exec_sealed(&self) -> bool {
        !self.exec_authority.load(Ordering::Acquire).is_null()
    }

    /// The sealed execution authority, or `None`.
    ///
    /// The pointer is published once under the process state lock and never replaced, so a
    /// borrowed authority is valid for as long as this `&Process`.
    fn exec_authority(&self) -> Option<&ExecAuthority> {
        let pointer = self.exec_authority.load(Ordering::Acquire);
        if pointer.is_null() {
            return None;
        }
        // SAFETY: `seal_exec_authority` published a fully initialized `Box::into_raw` pointer
        // with `Release` and never changes it; `Drop` frees it only after every reference to
        // this process is gone.
        Some(unsafe { &*pointer })
    }

    /// Reject an external `MAP` that would add executable content or replace the image.
    ///
    /// The process's own mappings are its own authority; the seal closes the construction
    /// capability the unprivileged spawner keeps after `PROC_EXEC_CRED`. Callers must hold the
    /// target address-space lock so the seal and the mapping set change atomically.
    pub fn authorize_map(
        &self,
        protection: u8,
        shared: bool,
        replace: bool,
        external: bool,
    ) -> Result<(), Errno> {
        if !external {
            return Ok(());
        }
        match self.exec_authority() {
            Some(authority) => exec::spawn_policy::constructor_map(
                if authority.forked {
                    0
                } else {
                    self.threads.load(Ordering::Acquire)
                },
                protection,
                shared && !authority.forked,
                replace,
            ),
            None => Ok(()),
        }
    }

    /// Reject an external `UNMAP`/`PROTECT` over the sealed image or one that grants execution.
    ///
    /// Callers must hold the target address-space lock, as for [`Self::authorize_map`].
    pub fn authorize_image_write(
        &self,
        start: u64,
        end: u64,
        protection: u8,
        external: bool,
    ) -> Result<(), Errno> {
        if !external {
            return Ok(());
        }
        match self.exec_authority() {
            Some(authority) => authority.authorize_image_write(start, end, protection),
            None => Ok(()),
        }
    }

    /// Admit the external first start: exactly the parsed ELF/interpreter entry for a fresh
    /// transition, or an in-image continuation for a sealed forked parent. The caller must hold
    /// the process state lock, which serialises this check with the credential transition.
    pub fn authorize_start(
        &self,
        entry: u64,
        external: bool,
        caller_sealed: bool,
    ) -> Result<(), Errno> {
        if !external {
            return Ok(());
        }
        let Some(authority) = self.exec_authority() else {
            return Ok(());
        };
        if self.threads.load(Ordering::Acquire) != 0 {
            return Err(Errno::EPERM);
        }
        authority.authorize_start(entry, true, caller_sealed)
    }

    /// Validate and rewrite the caller-built start stack before the elevated first thread exists.
    ///
    /// Only a fresh (non-fork) external start is rewritten: a `PROC_FORK` child inherits the
    /// parent's already-trusted stack and continuation. The caller must hold the target
    /// address-space lock and process state lock.
    pub fn authorize_stack(
        &self,
        space: &mut UserAddressSpace,
        stack_top: u64,
        external: bool,
        argument: u64,
        extended: bool,
    ) -> Result<(), Errno> {
        if !external {
            return Ok(());
        }
        let Some(authority) = self.exec_authority() else {
            return Ok(());
        };
        if authority.forked {
            return Ok(());
        }
        exec::spawn_policy::start(stack_top, argument, extended)?;
        rewrite_start_stack(space, stack_top, &authority.image)
    }

    /// Seal an authorized image into the process.
    ///
    /// Returns `Err(ENOEXEC)` when no image range was mapped, so an empty child is never
    /// elevated away from any executable authority.
    pub fn seal_exec_authority(
        &self,
        space: &UserAddressSpace,
        images: &[u64],
        image: ExecImage,
    ) -> Result<(), Errno> {
        let authority = ExecAuthority::snapshot(space, images, image, false)?;
        self.publish_exec_authority(&authority);
        Ok(())
    }

    /// Copy a sealed authority into a forked child.
    fn inherit_exec_authority(&self, source: &Process) {
        if let Some(authority) = source.exec_authority() {
            let mut forked = authority.clone();
            forked.forked = true;
            self.publish_exec_authority(&forked);
        }
    }

    fn publish_exec_authority(&self, authority: &ExecAuthority) {
        let pointer = Box::into_raw(Box::new(authority.clone()));
        self.exec_authority.store(pointer, Ordering::Release);
    }
    /// Account for one exiting thread; true when it was the last one.
    pub fn thread_exited(&self) -> bool {
        self.threads.fetch_sub(1, Ordering::AcqRel) <= 1
    }

    /// Publish a live thread so a process-directed signal can kick it.
    pub fn register_thread(&self, thread: &Arc<Thread>) {
        self.threads_live.lock().push(Arc::downgrade(thread));
        // L6: the donation graph must know the thread at birth. Registering lazily on the first
        // IPC call runs the graph's fixed-point refresh on a deep scheme-call frame; a child
        // that inherits several tty descriptors takes that path below the kernel stack guard and
        // double-faults (S952). Thread creation is a shallow, bounded syscall context, so the
        // graph is built here and the first request only reuses the existing entry.
        crate::sync::register_thread(thread);
    }

    /// Remove an exiting thread from the live-kick list.
    ///
    /// The list mirrors FreeBSD `thread_unlink` in `kern_thread.c` and NetBSD `lwp_free` in
    /// `kern_lwp.c`: the thread is removed from its process's thread list before its stack is
    /// reclaimed. Without this, every `THREAD_CREATE`/`THREAD_EXIT` cycle leaves one `Weak`
    /// entry behind, growing the list by 16 bytes per cycle until the churn exhausts the heap.
    pub fn unregister_thread(&self, thread: &Arc<Thread>) {
        let pointer = Arc::as_ptr(thread);
        self.threads_live.lock().retain(|weak| {
            weak.upgrade()
                .is_some_and(|live| Arc::as_ptr(&live) != pointer)
        });
    }

    /// True when any live thread has a registered PG-7 signal entry.
    ///
    /// Such a process has a libc entry that will run the disposition/default action in user
    /// space; a process without one must have its default action applied by the kernel.
    pub fn has_signal_entry(&self) -> bool {
        self.threads_live
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .any(|thread| thread.signal_entry.load(Ordering::Acquire) != 0)
    }

    /// True when at least one live thread does not mask `signo`.
    ///
    /// FreeBSD `sigtd` picks a thread whose `td_sigmask` does not contain the signal; when every
    /// thread masks it, `tdsendsignal` holds the signal (`SIG_HOLD`) instead of applying the
    /// default action. A process with no live thread is treated as accepting so a terminal
    /// target still reaches its default action.
    pub fn accepts_signal(&self, signo: u32) -> bool {
        let bit = signal_bit(signo);
        let mut any = false;
        for thread in self.threads_live.lock().iter().filter_map(Weak::upgrade) {
            any = true;
            if thread.sig_blocked.load(Ordering::Acquire) & bit == 0 {
                return true;
            }
        }
        !any
    }

    /// Install the C19 sigcode trampoline page when the image has not mapped it yet.
    ///
    /// `build_stack` installs it for kernel-built exec images. A userspace spawner
    /// (`raven_rt::spawn`, svcd services) maps its own image and stack, so the first caught
    /// kernel signal installs the page before the frame's `sf_ra` can point at it. Repeated
    /// deliveries see the existing VMA and return immediately.
    pub fn ensure_sigcode_page(&self) -> Result<(), Errno> {
        let mut slot = self.address_space.lock();
        let Some(address_space) = slot.as_mut() else {
            return Ok(());
        };
        if address_space.vmas().find(SIGCODE_BASE).is_some() {
            return Ok(());
        }
        install_sigcode(address_space).map_err(|_| Errno::ENOMEM)
    }

    /// Queue a signal, wake a `PROC_SIGRECV` waiter and kick every live thread.
    ///
    /// The kick is the PG-7 bridge from the kernel's per-process queue to libc's signal entry:
    /// `THREAD_KICK` bit 0 makes the return-to-user path resume at the registered entry, and an
    /// interruptible wait (`ppoll`, `read`, `waitpid`) returns `EINTR` so the handler can run.
    pub fn queue_signal(&self, signo: u32, sender: u64) {
        self.queue_signal_info(signo, sender, SI_USER_CODE, 0, 0);
    }

    /// Queue a signal carrying the `siginfo_t` fields the kernel owns.
    ///
    /// The kernel stores the sender pid, `si_code`, sender uid and the queued `sigval`; it never
    /// interprets the signal disposition. `PROC_SIGRECV` hands the fields back to libc, which
    /// owns the user pending set and constructs the public `siginfo_t`.
    pub fn queue_signal_info(&self, signo: u32, sender: u64, code: u32, uid: u32, value: u64) {
        self.pending_signals.lock().push_back(PendingSignal {
            signo,
            sender,
            code,
            uid,
            value,
        });
        self.signal_waiters.wake_all();
        self.kick_threads(signo);
    }

    /// Queue a signal for one thread (`THREAD_SIGQUEUE`).
    ///
    /// FreeBSD `tdsendsignal` with a non-NULL `td` lands in `td_sigqueue`; `issignal` merges the
    /// thread and process queues and `postsig` consumes the thread queue first. A masked record
    /// stays held (no `EINTR`); `sigprocmask` re-checks it when the mask opens.
    pub fn deliver_thread_signal(
        thread: &Arc<Thread>,
        signo: u32,
        sender: u64,
        code: u32,
        uid: u32,
        value: u64,
    ) {
        if thread.process.has_signal_entry() {
            // The libc entry only consumes the process queue (`PROC_SIGRECV_EX`); keep a
            // thread-directed send visible to it until the legacy registration is retired.
            thread
                .process
                .queue_signal_info(signo, sender, code, uid, value);
            return;
        }
        thread.pending_signals.lock().push_back(PendingSignal {
            signo,
            sender,
            code,
            uid,
            value,
        });
        thread.process.signal_waiters.wake_all();
        if thread.sig_blocked.load(Ordering::Acquire) & signal_bit(signo) != 0 {
            return;
        }
        thread.signal_wake.store(true, Ordering::Release);
        thread.kick_bits.fetch_or(KICK_CHECK, Ordering::AcqRel);
        if thread.interruptible.load(Ordering::Acquire) {
            let token = thread.block_token.load(Ordering::SeqCst);
            let token = (token != 0).then_some(token);
            let _ = crate::sched::wake(Arc::clone(thread), token, Errno::EINTR.to_ret());
        }
    }

    /// Kick every live thread of this process with the signal-check bit.
    ///
    /// A kick is meaningful when either libc registered the retired PG-7 entry or the process
    /// has a kernel `sigaction` handler for `signo`; otherwise the record stays queued for
    /// `PROC_SIGRECV` and no unrelated wait is disturbed.
    fn kick_threads(&self, signo: u32) {
        let kernel_handler = self.sigacts.lock().get(signo).is_caught();
        let bit = signal_bit(signo);
        let mut threads = self.threads_live.lock();
        threads.retain(|weak| {
            let Some(thread) = weak.upgrade() else {
                return false;
            };
            let legacy = thread.signal_entry.load(Ordering::Acquire) != 0;
            // A thread that masks this signal keeps the record pending; only a thread that can
            // accept it is kicked (FreeBSD `sigtd`). A legacy libc entry keeps the old
            // queue-and-kick contract until that path is retired.
            let accepts = thread.sig_blocked.load(Ordering::Acquire) & bit == 0;
            if !legacy && (!kernel_handler || !accepts) {
                return true;
            }
            // The kernel sigaction path needs the sticky bit too: `deliver_kernel_signal` runs
            // on every user return, but an interruptible wait must see the reason to return
            // `EINTR` instead of a bare successful wake (FreeBSD `signotify`).
            thread.kick_bits.fetch_or(KICK_CHECK, Ordering::AcqRel);
            thread.signal_wake.store(true, Ordering::Release);
            if thread.interruptible.load(Ordering::Acquire) {
                let token = thread.block_token.load(Ordering::SeqCst);
                let token = (token != 0).then_some(token);
                let _ = crate::sched::wake(thread, token, Errno::EINTR.to_ret());
            }
            true
        });
    }

    /// Pop the oldest signal that `blocked` does not mask and whose disposition is a user handler.
    ///
    /// FreeBSD `postsig` selects the action under `p_sigacts`; NetBSD `sigtd`/`sigismasked`
    /// leaves a masked signal queued. A `SIG_IGN` record is dropped when `sigaction` installs the
    /// ignore, so it is not selected here.
    pub fn next_kernel_signal(&self, blocked: u64) -> Option<(PendingSignal, SigAction)> {
        let thread = crate::sched::current_thread();
        // A live legacy `SIG_SETUP` entry owns its own dispositions and consumes the process
        // queue through `PROC_SIGRECV_EX`; the kernel table is not authoritative for it. Only a
        // genuinely caught kernel record is delivered here in that mode, exactly as before the
        // C19 migration completes.
        if self.has_signal_entry() {
            if let Some(thread) = &thread {
                // The retired entry owns the wake word; delivering its record consumes the
                // reason on the same return.
                thread.signal_wake.store(false, Ordering::Release);
            }
            let sigacts = self.sigacts.lock();
            let caught = |signal: &PendingSignal| {
                blocked & signal_bit(signal.signo) == 0 && sigacts.get(signal.signo).is_caught()
            };
            let record = thread
                .as_ref()
                .and_then(|thread| take_queued_where(&thread.pending_signals, caught))
                .or_else(|| take_queued_where(&self.pending_signals, caught))?;
            let action = sigacts.get(record.signo);
            if self.ensure_sigcode_page().is_err() {
                exit_process(Errno::ENOMEM.to_ret() as i32);
            }
            return Some((record, action));
        }
        loop {
            // FreeBSD `postsig` consumes the thread-directed queue (`td_sigqueue`) first, then
            // the process queue (`p_sigqueue`).
            let record = thread
                .as_ref()
                .and_then(|thread| take_queued(&thread.pending_signals, blocked))
                .or_else(|| take_queued(&self.pending_signals, blocked))?;
            let action = self.sigacts.lock().get(record.signo);
            if action.handler == SIG_IGN {
                // A record can outlive a `SIG_IGN` install only through the legacy path; drop it.
                continue;
            }
            if action.is_caught() {
                if self.ensure_sigcode_page().is_err() {
                    exit_process(Errno::ENOMEM.to_ret() as i32);
                }
                // The signal is delivered on this syscall return. If the mask change already set
                // the wake reason before the wait began, that interruption is still owed to the
                // wait; keep it sticky until `sched::kick_pending` consumes it (LC-14).
                if let Some(thread) = &thread
                    && thread.signal_wake.load(Ordering::Acquire)
                {
                    thread
                        .kick_bits
                        .fetch_or(crate::sched::KICK_SIGNAL, Ordering::AcqRel);
                }
                return Some((record, action));
            }
            // SIG_DFL reached delivery only because the signal was held while masked. Apply the
            // default action now, in `sigprocess` order, and keep looking for a handler signal.
            match status::default_action(record.signo) {
                None | Some(DefaultAction::Ignore) => continue,
                Some(DefaultAction::Terminate) => {
                    exit_process(status::signal_status(record.signo, false).wrapping_neg())
                }
                Some(DefaultAction::Core) => {
                    exit_process(status::signal_status(record.signo, true).wrapping_neg())
                }
                Some(DefaultAction::Stop) => {
                    self.apply_stop_default(record.signo);
                    continue;
                }
                Some(DefaultAction::Continue) => {
                    self.apply_continue_default();
                    continue;
                }
            }
        }
    }

    /// Apply a held `SIG_DFL` stop signal at delivery.
    fn apply_stop_default(&self, signo: u32) {
        if self.stop_signal.swap(signo, Ordering::AcqRel) == 0 {
            self.stop_reported.store(false, Ordering::Release);
        }
        notify_parent(self, false);
    }

    /// Apply a held `SIG_DFL` continue signal at delivery.
    fn apply_continue_default(&self) {
        if self.stop_signal.swap(0, Ordering::AcqRel) != 0 {
            self.continued.store(true, Ordering::Release);
            self.stop_reported.store(false, Ordering::Release);
        }
        notify_parent(self, false);
    }

    /// Apply a held default-action signal for the calling thread after it unblocks it.
    ///
    /// FreeBSD `issignal` applies `SIG_DFL` only after `SIGSETNAND(pending, td_sigmask)`; a
    /// signal that stayed masked must not terminate the process at generation time. Caught and
    /// ignored records are left to the delivery path; only held defaults are consumed here.
    pub fn apply_deferred_defaults(&self, blocked: u64) {
        loop {
            let thread = crate::sched::current_thread();
            let record = thread
                .as_ref()
                .and_then(|thread| take_deferred(&thread.pending_signals, self, blocked))
                .or_else(|| take_deferred(&self.pending_signals, self, blocked));
            let Some(record) = record else {
                return;
            };
            match status::default_action(record.signo) {
                None | Some(DefaultAction::Ignore) => {}
                Some(DefaultAction::Terminate) => {
                    exit_process(status::signal_status(record.signo, false).wrapping_neg())
                }
                Some(DefaultAction::Core) => {
                    exit_process(status::signal_status(record.signo, true).wrapping_neg())
                }
                Some(DefaultAction::Stop) => self.apply_stop_default(record.signo),
                Some(DefaultAction::Continue) => self.apply_continue_default(),
            }
        }
    }

    /// Pop the oldest queued signal.
    pub fn pop_signal(&self) -> Option<PendingSignal> {
        self.pending_signals.lock().pop_front()
    }

    /// Remove and return the oldest queued signal matching `predicate`, leaving the rest in
    /// order.
    ///
    /// This is the masked-signal contract: a signal the calling thread blocks is not selected,
    /// so it stays queued for a thread (or a later unmask) that accepts it (Illumos `fsig`,
    /// FreeBSD `sigtd`, NetBSD `sigismasked`). No pop/requeue window exists.
    pub fn pop_signal_where(
        &self,
        predicate: impl FnMut(&PendingSignal) -> bool,
    ) -> Option<PendingSignal> {
        let mut pending = self.pending_signals.lock();
        let index = pending.iter().position(predicate)?;
        pending.remove(index)
    }

    /// True when at least one signal is queued.
    pub fn has_pending_signal(&self) -> bool {
        !self.pending_signals.lock().is_empty()
    }

    /// Authoritative pending mask and record count for `thread`, whose own queue is included.
    ///
    /// The bit layout matches `sigprocmask` (signal 1 is bit 0). FreeBSD `sigpending` merges
    /// `td_sigqueue` with `p_sigqueue`.
    pub fn pending_snapshot(&self, thread: Option<&Thread>) -> (u64, usize) {
        let mut mask = 0u64;
        let mut count = 0usize;
        for signal in self.pending_signals.lock().iter() {
            mask |= signal_bit(signal.signo);
            count = count.saturating_add(1);
        }
        if let Some(thread) = thread {
            for signal in thread.pending_signals.lock().iter() {
                mask |= signal_bit(signal.signo);
                count = count.saturating_add(1);
            }
        }
        (mask, count)
    }

    /// Consume the oldest pending signal whose bit is in `set`, thread queue first.
    pub fn pop_signal_for(&self, thread: Option<&Thread>, set: u64) -> Option<PendingSignal> {
        if let Some(thread) = thread
            && let Some(record) = take_from_queue_set(&thread.pending_signals, set)
        {
            return Some(record);
        }
        take_from_queue_set(&self.pending_signals, set)
    }

    /// True when a signal whose bit is in `set` is queued for the process or `thread`.
    pub fn has_signal_for(&self, thread: Option<&Thread>, set: u64) -> bool {
        let matches = |signal: &PendingSignal| set & signal_bit(signal.signo) != 0;
        if let Some(thread) = thread
            && thread.pending_signals.lock().iter().any(matches)
        {
            return true;
        }
        self.pending_signals.lock().iter().any(matches)
    }

    /// True when at least one queued signal matches `predicate`.
    pub fn has_pending_signal_where(&self, predicate: impl FnMut(&PendingSignal) -> bool) -> bool {
        self.pending_signals.lock().iter().any(predicate)
    }
}

/// Remove the oldest queued signal the caller does not mask.
fn take_queued(queue: &Mutex<VecDeque<PendingSignal>>, blocked: u64) -> Option<PendingSignal> {
    let mut pending = queue.lock();
    let index = pending
        .iter()
        .position(|signal| blocked & signal_bit(signal.signo) == 0)?;
    pending.remove(index)
}

/// Remove the oldest queued signal matching `predicate`.
fn take_queued_where(
    queue: &Mutex<VecDeque<PendingSignal>>,
    mut predicate: impl FnMut(&PendingSignal) -> bool,
) -> Option<PendingSignal> {
    let mut pending = queue.lock();
    let index = pending.iter().position(&mut predicate)?;
    pending.remove(index)
}

/// Remove the oldest queued signal whose bit is in `set`.
fn take_from_queue_set(queue: &Mutex<VecDeque<PendingSignal>>, set: u64) -> Option<PendingSignal> {
    let mut pending = queue.lock();
    let index = pending
        .iter()
        .position(|signal| set & signal_bit(signal.signo) != 0)?;
    pending.remove(index)
}

/// Remove the oldest queued `SIG_DFL` signal whose default action is not ignore.
fn take_deferred(
    queue: &Mutex<VecDeque<PendingSignal>>,
    process: &Process,
    blocked: u64,
) -> Option<PendingSignal> {
    let sigacts = process.sigacts.lock();
    let mut pending = queue.lock();
    let index = pending.iter().position(|signal| {
        blocked & signal_bit(signal.signo) == 0
            && sigacts.get(signal.signo).handler == SIG_DFL
            && !matches!(
                status::default_action(signal.signo),
                None | Some(DefaultAction::Ignore)
            )
    })?;
    pending.remove(index)
}

/// Reparent every live child of `parent` to PID 1 (init).
///
/// Called once from the dying parent's exit path; the child keeps its own pid, group and
/// session, but its next `PROC_WAIT_EX` notification goes to init. A dying PID 1 does not
/// reparent (the system is ending).
pub fn reparent_children(parent: &Process) -> usize {
    if parent.id == 1 {
        return 0;
    }
    let children = child_pids(parent.id);
    let examined = children.len();
    let mut count = 0usize;
    for id in children {
        let Some(child) = lookup_pid(id) else {
            continue;
        };
        {
            let mut ids = child.ids.lock();
            if ids.ppid == parent.id {
                ids.ppid = 1;
                count = count.saturating_add(1);
            } else {
                continue;
            }
        }
        move_parent(child.id, parent.id, 1);
    }
    if count > 0 {
        // A child that exited before its parent was reparented is already a zombie; the PID 1
        // reaper may be blocked on the old parent, so wake it to scan its new children.
        if let Some(init) = lookup_pid(1) {
            init.child_waiters.wake_all();
        }
    }
    examined
}

/// Wake a parent waiting for a child event and optionally queue `SIGCHLD`.
///
/// The caller must not hold `process.state`; exit accounting reads the child's
/// accumulated time and the parent's signal queue.
pub fn notify_parent(process: &Process, sigchld: bool) {
    let ppid = process.ids.lock().ppid;
    if s194_trace() {
        kprintln!("s194: notify-parent child={} parent={}", process.id, ppid);
    }
    let Some(parent) = lookup_pid(ppid) else {
        return;
    };
    if sigchld {
        parent
            .child_system_ns
            .fetch_add(process.system_ns.load(Ordering::Acquire), Ordering::AcqRel);
        parent
            .child_user_ns
            .fetch_add(process.user_ns.load(Ordering::Acquire), Ordering::AcqRel);
        parent.child_maxrss_bytes.fetch_max(
            process.maxrss_bytes.load(Ordering::Acquire),
            Ordering::AcqRel,
        );
        let uid = process.ids.lock().uid;
        parent.queue_signal_info(SIGCHLD, process.id, CLD_EXITED_CODE, uid, 0);
    }
    parent.child_waiters.wake_all();
}

/// Mark an exited child reaped and remove its pid from the registry.
///
/// Returns `ECHILD` when the exit status was already consumed by another
/// `PROC_WAIT_EX`; PID 1 and the old handle wait keep their existing behavior.
pub fn reap_pid(process: &Process) -> Result<(), Errno> {
    if process.reaped.swap(true, Ordering::AcqRel) {
        return Err(Errno::ECHILD);
    }
    // FreeBSD `kern_wait4` folds the reaped child's `p_ru` into the parent's `p_cru` before it
    // reports the status, so a `getrusage(RUSAGE_CHILDREN)` immediately after `wait` sees it.
    // The exit notification queue only orders the parent's wakeup; the resource roll-up belongs
    // to the reap, which is exactly once per child.
    let ppid = process.ids.lock().ppid;
    if let Some(parent) = lookup_pid(ppid) {
        parent.usage.child_minflt.fetch_add(
            process.usage.minflt.load(Ordering::Acquire),
            Ordering::AcqRel,
        );
        parent.usage.child_majflt.fetch_add(
            process.usage.majflt.load(Ordering::Acquire),
            Ordering::AcqRel,
        );
        parent.usage.child_nvcsw.fetch_add(
            process.usage.nvcsw.load(Ordering::Acquire),
            Ordering::AcqRel,
        );
        parent.usage.child_nivcsw.fetch_add(
            process.usage.nivcsw.load(Ordering::Acquire),
            Ordering::AcqRel,
        );
    }
    ZOMBIES.lock().retain(|zombie| zombie.id != process.id);
    unregister_pid(process.id);
    Ok(())
}

/// True when the initfs contains the requested init path.
pub fn init_available(cmdline: &CmdLine) -> bool {
    let path = cmdline.get("init").unwrap_or("/init");
    initfs::lookup(path).is_some()
}

/// C19 sigacts selftest rows: install, read back, clear, and `execsigs`.
///
/// Returns the failing step name, or `None` when every row holds. Split from the
/// exit path so the host `_ut` test can prove the same rows without QEMU.
fn sigacts_selftest_check() -> Option<&'static str> {
    let mut table = SigActs::new();
    let handler = SigAction {
        handler: 0x1234,
        mask: 0,
        flags: 0,
    };
    table.set(status::SIGUSR1, handler);
    if table.get(status::SIGUSR1) != handler {
        return Some("readback");
    }
    table.set(status::SIGUSR1, SigAction::default_action());
    if table.get(status::SIGUSR1).handler != SIG_DFL {
        return Some("clear readback");
    }
    table.set(status::SIGUSR1, handler);
    table.set(
        status::SIGTERM,
        SigAction {
            handler: SIG_IGN,
            mask: 0,
            flags: 0,
        },
    );
    table.exec_reset();
    if table.get(status::SIGUSR1).handler != SIG_DFL
        || table.get(status::SIGTERM).handler != SIG_IGN
    {
        return Some("exec reset");
    }
    None
}

/// Run the sigacts selftest before PID 1 and exit QEMU through the C5 protocol.
fn sigacts_selftest() -> ! {
    if let Some(step) = sigacts_selftest_check() {
        kprintln!("s44: sigacts failed {step}");
        crate::boot::exit_qemu(0x11);
    }
    kprintln!("s44: sigacts table ok");
    crate::boot::exit_qemu(0x10);
}

/// Create PID 1 from the initfs and enter ring 3. On success this never returns.
pub fn start_init(cmdline: &CmdLine) -> Result<(), ProcessError> {
    if cmdline.get("s44-sigactscheck").is_some() {
        sigacts_selftest();
    }
    if cmdline.get("s192-size").is_some() {
        kprintln!(
            "s192: process={} sigacts={} capture={} waitq={} handle={} ids={} namespace={}",
            core::mem::size_of::<Process>(),
            core::mem::size_of::<SigActs>(),
            core::mem::size_of::<CaptureSlots>(),
            core::mem::size_of::<WaitQueue>(),
            core::mem::size_of::<HandleTable<Object>>(),
            core::mem::size_of::<ProcessIds>(),
            core::mem::size_of::<Namespace>(),
        );
    }
    // K657-1: `programbreak-selftest=1` runs the process-break adapter check on a throw-away
    // address space before `/init`. The x86-64 selftest exits QEMU through the C5 protocol.
    #[cfg(target_arch = "x86_64")]
    if cmdline.get("programbreak-selftest").is_some() {
        crate::memory::program_break_selftest::run();
        crate::boot::exit_qemu(0x10);
    }
    // S786: `aspace-selftest=1` checks the address-space fault-resolution contract on live
    // objects before `/init` runs.
    #[cfg(target_arch = "x86_64")]
    if cmdline.get("aspace-selftest").is_some() {
        crate::memory::uspace_selftest::run();
        crate::boot::exit_qemu(0x10);
    }
    // S919: `s919-stackpathcheck=1` measures the stack staging and the large-argument layout,
    // then keeps booting so the `/init` rows exercise the long and invalid pathnames.
    if cmdline.get("s919-stackpathcheck").is_some() {
        s919_selftest();
    }
    let path = cmdline.get("init").unwrap_or("/init");
    let entry = initfs::lookup(path).ok_or(ProcessError::NoInit)?;
    let data = entry.data;
    let elf = Elf::parse(data, TARGET_MACHINE, USER_MIN..USER_END).map_err(ProcessError::Elf)?;
    if elf.interp().is_some() {
        return Err(ProcessError::Interpreter);
    }

    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let ids = ProcessIds {
        ppid: 0,
        pgid: id,
        sid: id,
        uid: 0,
        euid: 0,
        gid: 0,
        egid: 0,
        suid: 0,
        sgid: 0,
        groups: [0; MAX_GROUPS],
        group_count: 0,
    };
    let address_space = AddressSpace::new().map_err(ProcessError::Map)?;
    let mut user_address_space = UserAddressSpace::new(address_space);
    let image_end = load_segments(&mut user_address_space, &elf, data, 0)?;
    let path_bytes = path.as_bytes();
    let argv: [&[u8]; 1] = [path_bytes];
    let aux = StackAuxv {
        phdr: elf.phdr_vaddr().unwrap_or(0),
        base: 0,
        entry: elf.entry(),
        phnum: elf.phnum() as u64,
        libc: 0,
    };
    let user_stack = {
        BOOTSTRAP_STACK.store(true, Ordering::Release);
        let built = build_stack(
            &mut user_address_space,
            path_bytes,
            &argv,
            &[],
            &[],
            &ids,
            aux,
        );
        BOOTSTRAP_STACK.store(false, Ordering::Release);
        built
    }?;

    note_process_created();
    let process = Arc::new(Process {
        dtrace_role: core::sync::atomic::AtomicU8::new(0),
        id,
        ids: Mutex::new(ids),
        umask: AtomicU32::new(raven_abi::types::umask::CMASK),
        path: String::from(path),
        command: Mutex::new(String::from(path)),
        #[cfg(feature = "boot-modules")]
        exec_metadata: Mutex::new(
            crate::module::exec_metadata::ExecMetadata::try_new(path_bytes, &argv)
                .map_err(|_| ProcessError::OutOfFrames)?,
        ),
        #[cfg(feature = "boot-modules")]
        module_helper: AtomicPtr::new(core::ptr::null_mut()),
        nice: AtomicI32::new(0),
        ctty: Mutex::new(None),
        address_space: Mutex::new(Some(user_address_space)),
        program_break: Mutex::new(ProgramBreak::new(image_end)),
        handles: Mutex::new(HandleTable::new()),
        exit_code: AtomicI32::new(0),
        threads: AtomicU32::new(0),
        threads_live: Mutex::new(Vec::new()),
        exiting: AtomicBool::new(false),
        torn_down: AtomicBool::new(false),
        exit_ready: AtomicBool::new(false),
        timer_count: Arc::new(AtomicU32::new(0)),
        dma_bytes: Arc::new(AtomicU64::new(0)),
        state: Mutex::new(ProcessState::Running),
        waiters: WaitQueue::new(),
        namespace: Mutex::new(Namespace::root()),
        root: Mutex::new(String::from("/")),
        schemes: Mutex::new(alloc::vec::Vec::new()),
        scheme_queue: Mutex::new(VecDeque::new()),
        scheme_waiters: WaitQueue::new(),
        active_requests: Mutex::new(alloc::vec::Vec::new()),
        client_requests: Mutex::new(alloc::vec::Vec::new()),
        capture_slots: Mutex::new(Box::new(CaptureSlots::new())),
        personality: Mutex::new(PersonalityState::native()),
        pending_signals: Mutex::new(VecDeque::new()),
        sigacts: Mutex::new(SigActs::new()),
        fork_signal: Mutex::new(None),
        pending_exec: Mutex::new(exec::Transition::Idle),
        exec_done: AtomicBool::new(false),
        exec_authority: AtomicPtr::new(core::ptr::null_mut()),
        signal_waiters: WaitQueue::new(),
        child_waiters: WaitQueue::new(),
        stop_signal: AtomicU32::new(0),
        stop_reported: AtomicBool::new(false),
        continued: AtomicBool::new(false),
        reaped: AtomicBool::new(false),
        limits: Mutex::new(default_limits()),
        start_ns: crate::time::now_ns(),
        last_syscall: AtomicU64::new(0),
        last_pc: AtomicU64::new(0),
        wait_object: AtomicU64::new(0),
        in_syscall: AtomicU32::new(0),
        last_submit_id: AtomicU64::new(0),
        last_recv_id: AtomicU64::new(0),
        last_send_id: AtomicU64::new(0),
        wake_fail: AtomicU32::new(0),
        wake_fail_detail: AtomicU64::new(0),
        wake_pending: AtomicU32::new(0),
        wake_last_cpu: AtomicU32::new(u32::MAX),
        system_ns: AtomicU64::new(0),
        user_ns: AtomicU64::new(0),
        child_system_ns: AtomicU64::new(0),
        child_user_ns: AtomicU64::new(0),
        maxrss_bytes: AtomicU64::new(0),
        child_maxrss_bytes: AtomicU64::new(0),
        usage: alloc::boxed::Box::new(UsageCounters::new()),
    });
    handle::install_initial(&mut process.handles.lock(), &process, true)
        .map_err(ProcessError::Handle)?;
    register_pid(&process);
    crate::sched::init().map_err(ProcessError::Sched)?;
    let thread = crate::sched::new_user_thread(&process, elf.entry(), user_stack, user_stack)
        .map_err(ProcessError::Sched)?;
    arch_syscall::init();

    kprintln!("process: starting {path}");
    kprintln!(
        "process: {path} entry={:#x} sp={:#x}",
        elf.entry(),
        user_stack
    );

    crate::sched::start_user(thread)
}

fn load_segments(
    address_space: &mut UserAddressSpace,
    elf: &Elf<'_>,
    data: &[u8],
    bias: u64,
) -> Result<u64, ProcessError> {
    let plan =
        raven_elf::plan_load_biased(elf, PAGE, bias, LoadMode::Copy).map_err(ProcessError::Elf)?;
    let mut image_end = 0u64;
    for step in plan {
        image_end = image_end.max(step.vaddr.saturating_add(step.len));
        address_space
            .vmas_mut()
            .try_reserve(1)
            .map_err(|_| ProcessError::OutOfFrames)?;
        address_space
            .vmas_mut()
            .insert(step.vaddr, step.len, step.prot, Backing::Anonymous)
            .map_err(|_| ProcessError::BadAddress)?;
        let mut mapper = address_space.mapper().map_err(ProcessError::Map)?;
        map_step(&mut mapper, data, step)?;
    }
    // The just-written code pages must be visible to instruction fetch before EL0 runs. The
    // aarch64 loader path keeps the D-cache clean per page (`map_step`) and drops every stale
    // instruction-cache line here.
    #[cfg(target_arch = "aarch64")]
    crate::arch::mmu::icache_invalidate_all();
    Ok(image_end)
}

fn map_step(
    mapper: &mut crate::memory::aspace::AddressSpaceMapper<'_>,
    data: &[u8],
    step: MapStep,
) -> Result<(), ProcessError> {
    let flags = prot_flags(step.prot)?;
    let pages = step.len / PAGE;
    let mut page = 0u64;
    while page < pages {
        let vaddr = step
            .vaddr
            .checked_add(page.saturating_mul(PAGE))
            .ok_or(ProcessError::BadAddress)?;
        let virt = VirtAddr::new(vaddr).ok_or(ProcessError::BadAddress)?;
        let physical = frame::alloc_zeroed_frame().ok_or(ProcessError::OutOfFrames)?;
        let destination = frame::phys_to_virt(physical);
        if destination.is_null() {
            return Err(ProcessError::OutOfFrames);
        }
        match step.kind {
            StepKind::File { offset } => {
                let source = file_bytes(data, offset, page, PAGE)?;
                // SAFETY: `destination` is a fresh zeroed frame mapped through the HHDM and
                // `source` is a page inside the validated ELF image.
                unsafe {
                    core::ptr::copy_nonoverlapping(source.as_ptr(), destination, PAGE as usize);
                }
            }
            StepKind::CopyTail { offset, len } => {
                let source = file_bytes(data, offset, 0, len)?;
                // SAFETY: same fresh frame; `len` is bounded by one page and the source range is
                // checked by `file_bytes`.
                unsafe {
                    core::ptr::copy_nonoverlapping(source.as_ptr(), destination, len as usize);
                }
            }
            StepKind::Zero => {}
        }
        // Make the bytes written through the HHDM visible to instruction fetch.
        #[cfg(target_arch = "aarch64")]
        // SAFETY: `destination` is a whole 4 KiB frame mapped read/write through the HHDM.
        unsafe {
            crate::arch::mmu::dcache_clean_range(destination as u64, PAGE);
        }
        mapper
            .map(virt, PhysAddr(physical.0), flags, PageSize::Size4K)
            .map_err(ProcessError::Map)?;
        page = page.saturating_add(1);
    }
    Ok(())
}

/// Load an exec image directly from the caller's user range.
///
/// The ELF header and program-header table were copied into a small kernel buffer; this path
/// copies each `PT_LOAD` page from the still-live caller image into a fresh frame, so the 4 MiB
/// kernel heap never holds the multi-MiB image. The ranges were validated by
/// [`raven_elf::Elf::parse_with_len`] and are checked again here.
pub(crate) fn load_segments_from_user(
    address_space: &mut UserAddressSpace,
    elf: &Elf<'_>,
    image_base: u64,
    image_len: u64,
    bias: u64,
) -> Result<u64, ProcessError> {
    let plan =
        raven_elf::plan_load_biased(elf, PAGE, bias, LoadMode::Copy).map_err(ProcessError::Elf)?;
    let mut image_end = 0u64;
    for step in plan {
        image_end = image_end.max(step.vaddr.saturating_add(step.len));
        address_space
            .vmas_mut()
            .try_reserve(1)
            .map_err(|_| ProcessError::OutOfFrames)?;
        address_space
            .vmas_mut()
            .insert(step.vaddr, step.len, step.prot, Backing::Anonymous)
            .map_err(|_| ProcessError::BadAddress)?;
        let mut mapper = address_space.mapper().map_err(ProcessError::Map)?;
        map_step_from_user(&mut mapper, image_base, image_len, step)?;
    }
    // The just-written code pages must be visible to instruction fetch before EL0 runs.
    #[cfg(target_arch = "aarch64")]
    crate::arch::mmu::icache_invalidate_all();
    Ok(image_end)
}

fn map_step_from_user(
    mapper: &mut crate::memory::aspace::AddressSpaceMapper<'_>,
    image_base: u64,
    image_len: u64,
    step: MapStep,
) -> Result<(), ProcessError> {
    let flags = prot_flags(step.prot)?;
    let pages = step.len / PAGE;
    let mut page = 0u64;
    while page < pages {
        let vaddr = step
            .vaddr
            .checked_add(page.saturating_mul(PAGE))
            .ok_or(ProcessError::BadAddress)?;
        let virt = VirtAddr::new(vaddr).ok_or(ProcessError::BadAddress)?;
        let physical = frame::alloc_zeroed_frame().ok_or(ProcessError::OutOfFrames)?;
        let destination = frame::phys_to_virt(physical);
        let result = (|| {
            if destination.is_null() {
                return Err(ProcessError::OutOfFrames);
            }
            match step.kind {
                StepKind::File { offset } => {
                    let file_offset = offset
                        .checked_add(page.saturating_mul(PAGE))
                        .ok_or(ProcessError::BadAddress)?;
                    copy_user_range(destination, image_base, image_len, file_offset, PAGE)?;
                }
                StepKind::CopyTail { offset, len } => {
                    copy_user_range(destination, image_base, image_len, offset, len)?;
                }
                StepKind::Zero => {}
            }
            // Make the bytes written through the HHDM visible to instruction fetch.
            #[cfg(target_arch = "aarch64")]
            // SAFETY: `destination` is a whole 4 KiB frame mapped read/write through the HHDM.
            unsafe {
                crate::arch::mmu::dcache_clean_range(destination as u64, PAGE);
            }
            mapper
                .map(virt, PhysAddr(physical.0), flags, PageSize::Size4K)
                .map_err(ProcessError::Map)
        })();
        if result.is_err() {
            // The new address space owns only installed leaves. A frame
            // that failed during usercopy or map is still ours to release.
            let _ = frame::free_frame(physical);
        }
        result?;
        page = page.saturating_add(1);
    }
    Ok(())
}

fn copy_user_range(
    destination: *mut u8,
    image_base: u64,
    image_len: u64,
    offset: u64,
    length: u64,
) -> Result<(), ProcessError> {
    let end = offset.checked_add(length).ok_or(ProcessError::BadAddress)?;
    if end > image_len {
        return Err(ProcessError::BadAddress);
    }
    let address = image_base
        .checked_add(offset)
        .ok_or(ProcessError::BadAddress)?;
    let length = usize::try_from(length).map_err(|_| ProcessError::BadAddress)?;
    // SAFETY: `destination` is a freshly zeroed frame mapped read/write through the HHDM and
    // `length` is at most one page; the slice is live for the duration of the copy.
    let destination = unsafe { core::slice::from_raw_parts_mut(destination, length) };
    let source = UserSlice::new(address, length as u64).map_err(|_| ProcessError::BadAddress)?;
    crate::usercopy::copy_from_user_prepared(destination, source)
        .map_err(|_| ProcessError::BadAddress)
}

fn file_bytes(data: &[u8], offset: u64, page: u64, length: u64) -> Result<&[u8], ProcessError> {
    let start = offset
        .checked_add(page.saturating_mul(PAGE))
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(ProcessError::BadAddress)?;
    let end = start
        .checked_add(usize::try_from(length).map_err(|_| ProcessError::BadAddress)?)
        .ok_or(ProcessError::BadAddress)?;
    data.get(start..end).ok_or(ProcessError::BadAddress)
}

fn prot_flags(bits: u8) -> Result<PageFlags, ProcessError> {
    let write = bits & (prot::WRITE as u8) != 0;
    let execute = bits & (prot::EXEC as u8) != 0;
    if write && execute {
        return Err(ProcessError::BadAddress);
    }
    Ok(if execute {
        PageFlags::user_rx()
    } else if write {
        PageFlags::user_rw()
    } else {
        PageFlags::user_ro()
    })
}

/// The `AT_*` values the exec path has already resolved for [`build_stack`].
///
/// The static path supplies the image's own values with `base == 0`; a dynamic exec supplies the
/// biased main-program header/entry and the interpreter load bias.
pub(crate) struct StackAuxv {
    /// `AT_PHDR`: the main image's program-header address.
    pub(crate) phdr: u64,
    /// `AT_BASE`: the interpreter load bias, or zero for a static image.
    pub(crate) base: u64,
    /// `AT_ENTRY`: the main image entry point.
    pub(crate) entry: u64,
    /// `AT_PHNUM`: the main image's program-header count.
    pub(crate) phnum: u64,
    /// Initfs archive offset of `libc.so.1` (`AT_RAVEN_LIBC`), or zero.
    pub(crate) libc: u64,
}

/// S919 stack/pathname staging diagnostics, enabled by `s919-stackpathcheck` on the kernel
/// command line.
pub(crate) fn s919_trace() -> bool {
    static STATE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s919-stackpathcheck");
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// Read one byte of the stack `build_stack` mapped in `space`.
///
/// The S919 probe runs before PID 1 and only when the diagnostic token is on the command line;
/// every read is translated through the live address space and bounds the offset inside one page.
fn s919_stack_byte(space: &mut UserAddressSpace, address: u64) -> Option<u8> {
    let mut mapper = space.mapper().ok()?;
    let virt = VirtAddr::new(address)?;
    let (physical, _, _) = mapper.translate(virt)?;
    let base = frame::phys_to_virt(frame::PhysAddr(physical.0));
    if base.is_null() {
        return None;
    }
    let offset = usize::try_from(address & PAGE.saturating_sub(1)).ok()?;
    // SAFETY: `physical` is the frame the live space maps at `address`; `offset` is inside that
    // page and `base` is its HHDM view.
    Some(unsafe { core::ptr::read_volatile(base.add(offset)) })
}

/// Read one 8-byte word of the stack `build_stack` mapped in `space`.
fn s919_stack_word(space: &mut UserAddressSpace, address: u64) -> Option<u64> {
    let mut bytes = [0u8; 8];
    for (index, slot) in bytes.iter_mut().enumerate() {
        let offset = u64::try_from(index).ok()?;
        *slot = s919_stack_byte(space, address.checked_add(offset)?)?;
    }
    Some(u64::from_le_bytes(bytes))
}

/// True when `address` names the NUL-terminated `expected` bytes on the mapped stack.
fn s919_stack_string_eq(space: &mut UserAddressSpace, address: u64, expected: &[u8]) -> bool {
    for (index, expected_byte) in expected.iter().enumerate() {
        let Some(offset) = u64::try_from(index).ok() else {
            return false;
        };
        let Some(byte) = address
            .checked_add(offset)
            .and_then(|address| s919_stack_byte(space, address))
        else {
            return false;
        };
        if byte != *expected_byte {
            return false;
        }
    }
    let Some(offset) = u64::try_from(expected.len()).ok() else {
        return false;
    };
    address
        .checked_add(offset)
        .and_then(|address| s919_stack_byte(space, address))
        == Some(0)
}

/// Verify the C8 block `build_stack` produced for the large-argument S919 probe.
fn s919_layout_ok(
    space: &mut UserAddressSpace,
    sp0: u64,
    args: &[Vec<u8>],
    env_count: usize,
    path: &[u8],
) -> Option<&'static str> {
    let Some(argc) = s919_stack_word(space, sp0) else {
        return Some("argc-read");
    };
    let Ok(expected_argc) = u64::try_from(args.len()) else {
        return Some("argc-convert");
    };
    if argc != expected_argc {
        return Some("argc");
    }
    let Some(argv0) = s919_stack_word(space, sp0.saturating_add(8)) else {
        return Some("argv0-read");
    };
    let Some(first_arg) = args.first() else {
        return Some("argv0-expected");
    };
    if !s919_stack_string_eq(space, argv0, first_arg) {
        return Some("argv0");
    }
    let Ok(env_count) = u64::try_from(env_count) else {
        return Some("env-convert");
    };
    let auxv = sp0
        .saturating_add(8)
        .saturating_add(argc.saturating_mul(8))
        .saturating_add(8)
        .saturating_add(env_count.saturating_mul(8))
        .saturating_add(8);
    let mut pagesz = None;
    let mut execfn = false;
    for index in 0..21u64 {
        let entry = auxv.saturating_add(index.saturating_mul(16));
        let Some(key) = s919_stack_word(space, entry) else {
            return Some("auxv-key");
        };
        let Some(value) = s919_stack_word(space, entry.saturating_add(8)) else {
            return Some("auxv-value");
        };
        match key {
            0 => break,
            6 => pagesz = Some(value),
            31 => execfn = s919_stack_string_eq(space, value, path),
            _ => {}
        }
    }
    if pagesz != Some(PAGE) {
        return Some("pagesz");
    }
    if !execfn {
        return Some("execfn");
    }
    None
}

/// S919 pre-`/init` probe: build a 64-argument/64-variable stack and prove the `ARG_MAX` refusal.
///
/// The production builder prints its staging/copy counts when `s919-stackpathcheck` is set; this
/// probe adds the large-input layout row without staging a userland image.
fn s919_selftest() {
    const ARG_COUNT: usize = 64;
    const ENV_COUNT: usize = 64;
    const STRING_LEN: usize = 512;
    let mut args_data: Vec<Vec<u8>> = Vec::new();
    for index in 0..ARG_COUNT {
        let byte = b'a'.saturating_add(u8::try_from(index % 26).unwrap_or(0));
        args_data.push(vec![byte; STRING_LEN]);
    }
    let mut env_data: Vec<Vec<u8>> = Vec::new();
    for _ in 0..ENV_COUNT {
        env_data.push(vec![b'S'; STRING_LEN]);
    }
    let args: Vec<&[u8]> = args_data.iter().map(Vec::as_slice).collect();
    let envs: Vec<&[u8]> = env_data.iter().map(Vec::as_slice).collect();
    let path = vec![b'p'; 256];
    let cwd = vec![b'c'; 128];
    let ids = ProcessIds {
        ppid: 0,
        pgid: 1,
        sid: 1,
        uid: 0,
        euid: 0,
        gid: 0,
        egid: 0,
        suid: 0,
        sgid: 0,
        groups: [0; MAX_GROUPS],
        group_count: 0,
    };
    let aux = StackAuxv {
        phdr: 0x40_0000,
        base: 0,
        entry: 0x40_1000,
        phnum: 4,
        libc: 0,
    };

    let Ok(space) = AddressSpace::new() else {
        crate::kprintln!("s919: selftest failed space");
        return;
    };
    let mut space = UserAddressSpace::new(space);
    BOOTSTRAP_STACK.store(true, Ordering::Release);
    let built = build_stack(&mut space, &path, &args, &envs, &cwd, &ids, aux);
    BOOTSTRAP_STACK.store(false, Ordering::Release);
    match built {
        Ok(sp0) => match s919_layout_ok(&mut space, sp0, &args_data, ENV_COUNT, &path) {
            None => crate::kprintln!("s919: selftest args={ARG_COUNT} env={ENV_COUNT} ok"),
            Some(step) => crate::kprintln!(
                "s919: selftest args={ARG_COUNT} env={ENV_COUNT} layout-failed step={step}"
            ),
        },
        Err(error) => crate::kprintln!("s919: selftest build {:?}", error),
    }
    drop(space);

    let mut big_data: Vec<Vec<u8>> = Vec::new();
    for _ in 0..300 {
        big_data.push(vec![b'x'; STRING_LEN]);
    }
    let big: Vec<&[u8]> = big_data.iter().map(Vec::as_slice).collect();
    let Ok(space) = AddressSpace::new() else {
        crate::kprintln!("s919: selftest failed space");
        return;
    };
    let mut space = UserAddressSpace::new(space);
    BOOTSTRAP_STACK.store(true, Ordering::Release);
    let refused = build_stack(
        &mut space,
        &path,
        &big,
        &[],
        &[],
        &ids,
        StackAuxv {
            phdr: 0x40_0000,
            base: 0,
            entry: 0x40_1000,
            phnum: 4,
            libc: 0,
        },
    );
    BOOTSTRAP_STACK.store(false, Ordering::Release);
    match refused {
        Err(ProcessError::ArgTooLong) => crate::kprintln!("s919: selftest overlength=ArgTooLong"),
        Ok(_) => crate::kprintln!("s919: selftest overlength=accepted"),
        Err(error) => crate::kprintln!("s919: selftest overlength={:?}", error),
    }
    drop(space);
}

fn build_stack(
    address_space: &mut UserAddressSpace,
    path: &[u8],
    argv: &[&[u8]],
    envp: &[&[u8]],
    cwd: &[u8],
    ids: &ProcessIds,
    aux: StackAuxv,
) -> Result<u64, ProcessError> {
    // PG-50: `rsp == sp0`, 16-byte aligned, with the C8 argv/envp/auxv block at `sp0`.
    const AT_PHDR: u64 = 3;
    const AT_PHENT: u64 = 4;
    const AT_PHNUM: u64 = 5;
    const AT_PAGESZ: u64 = 6;
    const AT_BASE: u64 = 7;
    const AT_FLAGS: u64 = 8;
    const AT_ENTRY: u64 = 9;
    const AT_UID: u64 = 11;
    const AT_EUID: u64 = 12;
    const AT_GID: u64 = 13;
    const AT_EGID: u64 = 14;
    const AT_PLATFORM: u64 = 15;
    const AT_HWCAP: u64 = 16;
    const AT_CLKTCK: u64 = 17;
    const AT_SECURE: u64 = 23;
    const AT_RANDOM: u64 = 25;
    const AT_HWCAP2: u64 = 26;
    const AT_EXECFN: u64 = 31;
    const AT_MINSIGSTKSZ: u64 = 51;
    /// The Raven cwd slot consumed by the libc start (`raven-sys` `AT_RAVEN_CWD`).
    const AT_RAVEN_CWD: u64 = 0x7005;
    /// Initfs archive offset of `libc.so.1`, consumed by the dynamic loader.
    const PHENT: u64 = 56;
    const ARG_MAX: usize = 128 * 1024;
    const MAX_COUNT: usize = 4096;

    if argv.len() > MAX_COUNT || envp.len() > MAX_COUNT {
        return Err(ProcessError::ArgTooLong);
    }
    let platform = platform_name();
    let mut string_bytes = path
        .len()
        .checked_add(1)
        .and_then(|total| total.checked_add(platform.len().saturating_add(1)))
        .ok_or(ProcessError::ArgTooLong)?;
    for argument in argv {
        string_bytes = string_bytes
            .checked_add(argument.len().saturating_add(1))
            .ok_or(ProcessError::ArgTooLong)?;
    }
    for variable in envp {
        string_bytes = string_bytes
            .checked_add(variable.len().saturating_add(1))
            .ok_or(ProcessError::ArgTooLong)?;
    }
    if string_bytes > ARG_MAX {
        return Err(ProcessError::ArgTooLong);
    }

    let stack_base = address_space.stack_base();
    let random = random16();
    // FreeBSD `exec_copyout_strings` copies only `ARG_MAX - stringspace` bytes, the strings that
    // were actually placed, and then the vector table (`sys/kern/kern_exec.c:1853`). Stage the
    // same suffix: the reserved stack stays `USER_STACK_SIZE`, but the vector and the copy bottom
    // out at the used initial stack instead of a full-size buffer of zeros.
    let auxv_pairs = 21usize;
    let words = 1usize
        .checked_add(argv.len())
        .and_then(|total| total.checked_add(1))
        .and_then(|total| total.checked_add(envp.len()))
        .and_then(|total| total.checked_add(1))
        .and_then(|total| total.checked_add(auxv_pairs.saturating_mul(2)))
        .and_then(|total| total.checked_add(2))
        .ok_or(ProcessError::ArgTooLong)?;
    let block_bytes = words.checked_mul(8).ok_or(ProcessError::ArgTooLong)?;
    let mut placed_bytes = random.map_or(0, |seed| seed.len());
    placed_bytes = placed_bytes
        .checked_add(platform.len().saturating_add(1))
        .ok_or(ProcessError::ArgTooLong)?;
    placed_bytes = placed_bytes
        .checked_add(path.len().saturating_add(1))
        .ok_or(ProcessError::ArgTooLong)?;
    if !cwd.is_empty() {
        placed_bytes = placed_bytes
            .checked_add(cwd.len().saturating_add(1))
            .ok_or(ProcessError::ArgTooLong)?;
    }
    for argument in argv {
        placed_bytes = placed_bytes
            .checked_add(argument.len().saturating_add(1))
            .ok_or(ProcessError::ArgTooLong)?;
    }
    for variable in envp {
        placed_bytes = placed_bytes
            .checked_add(variable.len().saturating_add(1))
            .ok_or(ProcessError::ArgTooLong)?;
    }
    // The block keeps its 16-byte gap and 16-byte alignment, so round the used suffix up to the
    // next word boundary; `block_start` below then lands on the buffer base.
    let tail = placed_bytes
        .checked_add(block_bytes)
        .and_then(|total| total.checked_add(16))
        .ok_or(ProcessError::ArgTooLong)?;
    let used = tail
        .checked_add(tail.wrapping_neg() & 0xf)
        .ok_or(ProcessError::ArgTooLong)?;
    let stack_size = usize::try_from(USER_STACK_SIZE).map_err(|_| ProcessError::ArgTooLong)?;
    if used > stack_size {
        return Err(ProcessError::ArgTooLong);
    }
    let staging_start = stack_size
        .checked_sub(used)
        .ok_or(ProcessError::ArgTooLong)?;
    // The staged suffix is the top of the reserved stack, so every string address is relative to
    // the buffer origin, not the stack base.
    let buffer_base = stack_base
        .checked_add(u64::try_from(staging_start).map_err(|_| ProcessError::BadAddress)?)
        .ok_or(ProcessError::BadAddress)?;
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(used)
        .map_err(|_| ProcessError::OutOfFrames)?;
    buffer.resize(used, 0);
    let mut cursor = buffer.len();

    // AT_RANDOM comes from the same qualified pool as GETRANDOM. A weak-only or absent pool is
    // not eligible, so the stack build fails closed; only PID 1, the named bootstrap stage,
    // may start without it (it links no libc start and no SSP consumer). A spawner must obtain
    // the seed with GETRANDOM before it starts a protected child.
    let random_address = match random {
        Some(random) => {
            let random_start = cursor
                .checked_sub(random.len())
                .ok_or(ProcessError::ArgTooLong)?;
            let random_slot = buffer
                .get_mut(random_start..cursor)
                .ok_or(ProcessError::BadAddress)?;
            random_slot.copy_from_slice(&random);
            cursor = random_start;
            buffer_base
                .checked_add(u64::try_from(cursor).map_err(|_| ProcessError::BadAddress)?)
                .ok_or(ProcessError::BadAddress)?
        }
        None if BOOTSTRAP_STACK.load(Ordering::Acquire) => {
            kprintln!("process: bootstrap AT_RANDOM unavailable");
            0
        }
        None => {
            kprintln!("process: qualified AT_RANDOM unavailable");
            return Err(ProcessError::Sched(Errno::EAGAIN));
        }
    };

    let platform_address = place_bytes(&mut buffer, &mut cursor, buffer_base, platform.as_bytes())?;
    let path_address = place_bytes(&mut buffer, &mut cursor, buffer_base, path)?;
    // The caller's working directory survives `execve` (POSIX) but lives in userspace; the
    // request carries it and it becomes the new image's `AT_RAVEN_CWD`. An empty cwd keeps the
    // historical `0` slot, which the libc start treats as "no startup cwd".
    let cwd_address = if cwd.is_empty() {
        0
    } else {
        place_bytes(&mut buffer, &mut cursor, buffer_base, cwd)?
    };
    let mut argv_addresses = Vec::new();
    argv_addresses
        .try_reserve(argv.len())
        .map_err(|_| ProcessError::OutOfFrames)?;
    for argument in argv {
        argv_addresses.push(place_bytes(
            &mut buffer,
            &mut cursor,
            buffer_base,
            argument,
        )?);
    }
    let mut env_addresses = Vec::new();
    env_addresses
        .try_reserve(envp.len())
        .map_err(|_| ProcessError::OutOfFrames)?;
    for variable in envp {
        env_addresses.push(place_bytes(
            &mut buffer,
            &mut cursor,
            buffer_base,
            variable,
        )?);
    }

    let block_start = cursor
        .checked_sub(
            block_bytes
                .checked_add(16)
                .ok_or(ProcessError::ArgTooLong)?,
        )
        .ok_or(ProcessError::ArgTooLong)?
        & !0xf;
    if block_start
        .checked_add(block_bytes)
        .ok_or(ProcessError::ArgTooLong)?
        > cursor
    {
        return Err(ProcessError::ArgTooLong);
    }

    let mut block_cursor = block_start;
    write_word(
        &mut buffer,
        &mut block_cursor,
        u64::try_from(argv.len()).map_err(|_| ProcessError::ArgTooLong)?,
    )?;
    for address in &argv_addresses {
        write_word(&mut buffer, &mut block_cursor, *address)?;
    }
    write_word(&mut buffer, &mut block_cursor, 0)?;
    for address in &env_addresses {
        write_word(&mut buffer, &mut block_cursor, *address)?;
    }
    write_word(&mut buffer, &mut block_cursor, 0)?;
    for (key, value) in [
        (AT_PHDR, aux.phdr),
        (AT_PHENT, PHENT),
        (AT_PHNUM, aux.phnum),
        (AT_PAGESZ, PAGE),
        (AT_BASE, aux.base),
        (AT_FLAGS, 0),
        (AT_ENTRY, aux.entry),
        (AT_UID, u64::from(ids.uid)),
        (AT_EUID, u64::from(ids.euid)),
        (AT_GID, u64::from(ids.gid)),
        (AT_EGID, u64::from(ids.egid)),
        (AT_PLATFORM, platform_address),
        (AT_HWCAP, 0),
        (AT_CLKTCK, 100),
        (AT_SECURE, 0),
        (AT_RANDOM, random_address),
        (AT_HWCAP2, 0),
        (AT_EXECFN, path_address),
        (AT_MINSIGSTKSZ, 8192),
        (AT_RAVEN_CWD, cwd_address),
        (AT_RAVEN_LIBC, aux.libc),
    ] {
        write_word(&mut buffer, &mut block_cursor, key)?;
        write_word(&mut buffer, &mut block_cursor, value)?;
    }
    write_word(&mut buffer, &mut block_cursor, 0)?;
    write_word(&mut buffer, &mut block_cursor, 0)?;
    if block_cursor > cursor {
        return Err(ProcessError::ArgTooLong);
    }
    let sp0 = buffer_base
        .checked_add(u64::try_from(block_start).map_err(|_| ProcessError::BadAddress)?)
        .ok_or(ProcessError::BadAddress)?;

    address_space
        .vmas_mut()
        .try_reserve(1)
        .map_err(|_| ProcessError::OutOfFrames)?;
    address_space
        .vmas_mut()
        .insert(
            stack_base,
            USER_STACK_SIZE,
            (prot::READ | prot::WRITE) as u8,
            Backing::Anonymous,
        )
        .map_err(|_| ProcessError::BadAddress)?;
    let mut mapper = address_space.mapper().map_err(ProcessError::Map)?;
    let pages = USER_STACK_SIZE / PAGE;
    let mut page = 0u64;
    let mut copied_pages = 0usize;
    let mut copied_bytes = 0usize;
    while page < pages {
        let vaddr = stack_base
            .checked_add(page.saturating_mul(PAGE))
            .ok_or(ProcessError::BadAddress)?;
        let virt = VirtAddr::new(vaddr).ok_or(ProcessError::BadAddress)?;
        let physical = frame::alloc_zeroed_frame().ok_or(ProcessError::OutOfFrames)?;
        let destination = frame::phys_to_virt(physical);
        if destination.is_null() {
            return Err(ProcessError::OutOfFrames);
        }
        let page_start =
            usize::try_from(page.saturating_mul(PAGE)).map_err(|_| ProcessError::BadAddress)?;
        let page_end = page_start
            .checked_add(PAGE as usize)
            .ok_or(ProcessError::BadAddress)?;
        // Everything below the used suffix is already zero in the fresh frame; only the pages
        // that intersect the staged suffix are copied.
        if page_end > staging_start {
            let copy_start = page_start.max(staging_start);
            let source_start = copy_start
                .checked_sub(staging_start)
                .ok_or(ProcessError::BadAddress)?;
            let destination_offset = copy_start
                .checked_sub(page_start)
                .ok_or(ProcessError::BadAddress)?;
            let length = page_end
                .checked_sub(copy_start)
                .ok_or(ProcessError::BadAddress)?;
            let source_end = source_start
                .checked_add(length)
                .ok_or(ProcessError::BadAddress)?;
            let source = buffer
                .get(source_start..source_end)
                .ok_or(ProcessError::BadAddress)?;
            // SAFETY: `destination` is a fresh zeroed frame mapped through the HHDM; `source` is
            // the staged suffix intersection for this page, and `destination_offset + length`
            // stays inside that whole frame.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    source.as_ptr(),
                    destination.add(destination_offset),
                    length,
                );
            }
            copied_pages = copied_pages.saturating_add(1);
            copied_bytes = copied_bytes.saturating_add(length);
        }
        mapper
            .map(
                virt,
                PhysAddr(physical.0),
                PageFlags::user_rw(),
                PageSize::Size4K,
            )
            .map_err(ProcessError::Map)?;
        page = page.saturating_add(1);
    }
    if s919_trace() {
        crate::kprintln!(
            "s919: stack staging={} mapped={} copied={} copied-bytes={}",
            used,
            pages,
            copied_pages,
            copied_bytes
        );
    }
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    install_sigcode(address_space)?;
    Ok(sp0)
}

/// Install the C19 sigcode page at [`SIGCODE_BASE`] in `address_space`.
///
/// The page is read-only+exec and anonymous, so `release`/`free_user_frames` reclaim its frame.
/// The handler's `sf_ra` points at the first byte; returning runs `mov eax, SIGRETURN; syscall`.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn install_sigcode(address_space: &mut UserAddressSpace) -> Result<(), ProcessError> {
    address_space
        .vmas_mut()
        .try_reserve(1)
        .map_err(|_| ProcessError::OutOfFrames)?;
    address_space
        .vmas_mut()
        .insert(
            SIGCODE_BASE,
            PAGE,
            (prot::READ | prot::EXEC) as u8,
            Backing::Anonymous,
        )
        .map_err(|_| ProcessError::BadAddress)?;
    let mut mapper = address_space.mapper().map_err(ProcessError::Map)?;
    let virt = VirtAddr::new(SIGCODE_BASE).ok_or(ProcessError::BadAddress)?;
    let physical = frame::alloc_zeroed_frame().ok_or(ProcessError::OutOfFrames)?;
    let destination = frame::phys_to_virt(physical);
    if destination.is_null() {
        let _ = frame::free_frame(physical);
        return Err(ProcessError::OutOfFrames);
    }
    // SAFETY: `destination` is a fresh zeroed frame mapped through the HHDM; `SIGCODE` is a
    // static byte array no longer than the page.
    unsafe {
        core::ptr::copy_nonoverlapping(SIGCODE.as_ptr(), destination, SIGCODE.len());
    }
    mapper
        .map(
            virt,
            PhysAddr(physical.0),
            PageFlags::user_rx(),
            PageSize::Size4K,
        )
        .map_err(ProcessError::Map)?;
    Ok(())
}

/// Place one NUL-terminated string below `cursor` and return its user address.
fn place_bytes(
    buffer: &mut [u8],
    cursor: &mut usize,
    base: u64,
    bytes: &[u8],
) -> Result<u64, ProcessError> {
    let need = bytes.len().checked_add(1).ok_or(ProcessError::ArgTooLong)?;
    let start = cursor.checked_sub(need).ok_or(ProcessError::ArgTooLong)?;
    let slot = buffer
        .get_mut(start..*cursor)
        .ok_or(ProcessError::BadAddress)?;
    slot.fill(0);
    if let Some(destination) = slot.get_mut(..bytes.len()) {
        destination.copy_from_slice(bytes);
    }
    *cursor = start;
    base.checked_add(u64::try_from(start).map_err(|_| ProcessError::BadAddress)?)
        .ok_or(ProcessError::BadAddress)
}

/// `AT_PLATFORM` spelling for the build architecture.
fn platform_name() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        "x86_64"
    }
    #[cfg(target_arch = "aarch64")]
    {
        "aarch64"
    }
    #[cfg(target_arch = "riscv64")]
    {
        "riscv64"
    }
}

fn write_word(buffer: &mut [u8], cursor: &mut usize, value: u64) -> Result<(), ProcessError> {
    let end = (*cursor).checked_add(8).ok_or(ProcessError::BadAddress)?;
    let slot = buffer
        .get_mut(*cursor..end)
        .ok_or(ProcessError::BadAddress)?;
    slot.copy_from_slice(&value.to_le_bytes());
    *cursor = end;
    Ok(())
}

/// 16 bytes for `AT_RANDOM` from the qualified ChaCha20 pool.
///
/// `None` means the pool has no qualified seed; the auxv pair is then zero and `GETRANDOM`
/// returns the documented `EAGAIN` instead of serving a predictable fallback.
fn random16() -> Option<[u8; 16]> {
    let mut bytes = [0u8; 16];
    crate::time::entropy_fill(&mut bytes).ok()?;
    Some(bytes)
}

/// The ELF machine of the running kernel.
#[cfg(target_arch = "x86_64")]
const TARGET_MACHINE: Machine = Machine::X86_64;
/// The ELF machine of the running kernel.
#[cfg(target_arch = "aarch64")]
const TARGET_MACHINE: Machine = Machine::Aarch64;

fn cleanup_evidence(process: &Process) -> bool {
    if !paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s69-cleanupcheck")
    {
        return false;
    }
    let command = process.command.lock();
    command.starts_with("s69-") && !command.starts_with("s69-victim")
}

/// One-shot process teardown: scheme teardown, address space, handle table, exit reporting.
///
/// The first caller wins; later callers (the last-thread path racing an `EXIT`, a terminate
/// racing the target's own exit) observe `torn_down` and do nothing.
///
/// `own_context` is true when the teardown runs on a thread of the dying process itself (the
/// `EXIT` path).  Only then may the address space be released with
/// [`UserAddressSpace::release`], which switches CR3 to the kernel root: a foreign caller
/// (terminating another process, reaping an unstarted child) must keep its own CR3, because it
/// returns to user mode through `sysret`.  The cold path frees the target's frames and page
/// tables without switching, after [`crate::sched::quiesce_process`] has proved that no thread of
/// the target is current on any CPU; the scheduler filter drops its runnable threads from the
/// run queues.
///
/// The per-exit evidence prints (`s24`/`s25`/`s21`/`s36` counters) belong to the dying
/// thread's own exit path and run in that context only; a foreign caller skips them (an
/// unstarted process has no thread to print from, and a terminated process prints on its last
/// thread's exit).
/// Presence check for a boot command-line gate without building the 64-token `CmdLine` table.
///
/// `teardown` runs on the 28 KiB kernel stack. An inlined `CmdLine::parse` copy is about 1.5 KiB,
/// and the seven gate copies below exhausted the stack before the IPC/event close hooks ran (the
/// K434 init-exit double fault). This is the same token walk the s17 gate already uses.
fn cmdline_has(key: &str) -> bool {
    paging::cmdline().split_ascii_whitespace().any(|token| {
        token == key
            || token
                .strip_prefix(key)
                .is_some_and(|rest| rest.starts_with('='))
    })
}

/// S194 teardown-stage trace, enabled by `s194-trace` on the kernel command line.
pub(crate) fn s194_trace() -> bool {
    cmdline_has("s194-trace")
}

fn teardown(process: &Arc<Process>, code: i32, own_context: bool) {
    if process.torn_down.swap(true, Ordering::AcqRel) {
        return;
    }
    #[cfg(feature = "boot-modules")]
    crate::module::process_hooks::retire(process);
    #[cfg(target_arch = "aarch64")]
    crate::driver::forget_dma_hint(process.id);
    if s194_trace() {
        kprintln!(
            "s194: teardown start pid={} own={}",
            process.id,
            own_context
        );
    }
    // FreeBSD `exit1`/NetBSD `exit_lwps`: every sibling stops before the vmspace is released.
    // `terminate_once` has already published `exiting` and asked the other CPUs to reschedule;
    // wait until none of them is still current, so no thread can execute user code (or read a
    // TLS block) while the address space and its frames are freed.

    // The pid registry keeps a weak zombie entry until `PROC_WAIT_EX` reaps the status; a weak
    // entry whose process is gone is removed by `lookup_pid`.
    // Fail pending scheme requests and remove the registry entries while the server page tables
    // still exist, so capture mappings can be removed before the address space is released.
    // The IPC/router/event teardown takes wait/scheduler locks; mask interrupts for it, but keep
    // the address-space release interruptible for the TLB shootdown.
    {
        let _irq = crate::sync::critical();
        ipc::on_process_exit(process);
    }
    // The RSS high-water mark is snapshotted in `terminate_once` before IPC teardown; do not
    // walk the address space again after that teardown has altered the mappings.
    // Exiting siblings and a detached root can still reference file
    // frames. Serialize removal with shrink through the final frame walk.
    let lifecycle = crate::memory::uspace::backing_lifecycle();
    let address_space = process.address_space.lock().take();
    crate::memory::uspace::forget_mem_aliases(process.id);
    if let Some(address_space) = address_space {
        if own_context {
            address_space.release();
        } else {
            // The foreign caller keeps its own CR3; the address-space destructor publishes
            // destruction intent, waits for any deferred borrower/CPU departure, frees the data
            // mappings and retires the root exactly once.
            drop(address_space);
        }
    }
    drop(lifecycle);
    // A dead process can no longer call syscalls: drop its handle table so DMA buffers and
    // every other object release their resources even while a last reference to the process
    // survives elsewhere (for example on the abandoned stack of its dead thread). Object drops
    // can wake waiters and take the scheduler lock, so mask interrupts for this section. Pager
    // client handles still open at exit retire here, before the table is replaced.
    let pager_handles = {
        let table = process.handles.lock();
        let mut handles = Vec::new();
        table.for_each_live(|_, object, _, _| {
            if let Object::Memory(memory) = object
                && memory.has_release()
                && !memory.is_pager(process)
            {
                handles.push(memory.clone());
            }
        });
        handles
    };
    {
        let _irq = crate::sync::critical();
        let handles = core::mem::replace(&mut *process.handles.lock(), HandleTable::new());
        drop(handles);
    }
    for memory in pager_handles {
        memory.remove_client_ref();
    }
    // S69 cleanup evidence: every kernel-owned resource count plus the process-local waiter and
    // request queues after the table was replaced.  The line is gated to fixture command names so
    // the ten-thousand-exit soak does not flood the serial log; the fixture sets them with
    // PROC_SET_COMMAND.  It runs in both own and foreign teardown contexts because the interesting
    // `PROC_TERMINATE` path is foreign.
    if cleanup_evidence(process) {
        let command = process.command.lock().clone();
        let (heap_used, _) = crate::memory::heap::stats();
        kprintln!(
            "s69: exit {} processes={} zombies={} handles={} lineage={} timers={} timers_live={} dma={} dma_live={} irq={} mmio={} events={} captures={} pager={} wait={} childwait={} sigwait={} schemewait={} client={} active={} queued={} stack_fresh={} stack_cached={} heap={}",
            command,
            processes().len(),
            ZOMBIES.lock().len(),
            process.handles.lock().len(),
            crate::process::handle::lineage_nodes(),
            process.timer_count.load(Ordering::Acquire),
            crate::event::live_timers(),
            process.dma_bytes.load(Ordering::Acquire),
            crate::driver::dma_in_use(),
            crate::driver::irq::live_objects(),
            crate::process::handle::live_mmio(),
            crate::event::live_queues(),
            ipc::capture::frames_in_use(),
            crate::process::handle::pager_objects(),
            process.waiters.len(),
            process.child_waiters.len(),
            process.signal_waiters.len(),
            process.scheme_waiters.len(),
            process.client_requests.lock().len(),
            process.active_requests.lock().len(),
            process.scheme_queue.lock().len(),
            crate::sched::thread::stack_fresh(),
            crate::sched::thread::stack_cached(),
            heap_used
        );
    }
    // S16 churn evidence: after the handle table is replaced, the process must own no handles
    // and no lineage nodes that are not kept alive by a descendant in another process. The
    // controller terminates the fixture server first, so its own final line is the baseline.
    // Keep this own-context only: a foreign teardown (terminate/reap) must return through the
    // caller's path, the S40 rule for every teardown evidence print.
    if own_context && cmdline_has("s16-teardowncheck") {
        crate::log::marker_line(format_args!(
            "s16: exit {} handles={} lineage={}",
            process.path,
            process.handles.lock().len(),
            crate::process::handle::lineage_nodes()
        ));
    }
    // S17 pager evidence: once both the address space and the handle table are gone, no
    // pager-backed object may survive in this process. Own-context only, like every other
    // teardown print (S40). `split_ascii_whitespace` keeps this path off the deep `CmdLine`
    // parser: a pager fault already leaves the teardown close to the 20 KiB kernel stack.
    if own_context
        && paging::cmdline()
            .split_ascii_whitespace()
            .any(|token| token == "s17-pagecheck")
    {
        kprintln!(
            "s17: exit {} pager_objects={}",
            process.path,
            crate::process::handle::pager_objects()
        );
    }
    if process.id == 1 {
        // PID 1 halts here, before the normal parent notification path.
        ipc::report_exit(process);
        // The C5 test marker must survive the boot-console handoff: finish_boot() silences
        // routine diagnostics after getty takes the console, but the harness still anchors the
        // final init exit status on this exact line.
        crate::log::marker_line(core::format_args!("init exited ({code})"));
        if crate::log::test_exit() {
            crate::boot::exit_qemu(if code == 0 { 0x10 } else { 0x11 });
        }
        crate::arch::halt()
    }
    // Keep the interactive console quiet for normal child exits: `init exited` above is the
    // stable test marker. The per-process detail remains available with `log-level=debug`.
    crate::kdebug!("process: {} exited ({code})", process.path);
    // The per-exit evidence prints belong to the dying thread's own context; a foreign teardown
    // (reaping an unstarted process, terminating another) must return to its caller without
    // them.
    if !own_context {
        return;
    }
    // S24 leak evidence: the free-frame count after every child exit.
    if cmdline_has("s24-framecheck") {
        kprintln!("s24: frames free={}", frame::stats().free_bytes);
        // K570: the pty-churn frame line rides the same gate. A second top-level parse/print
        // block enlarged the teardown frame past the kernel stack (K536 rev187 double fault).
        if cmdline_has("s24-alloccheck") {
            kprintln!("s24: frames allocated={}", frame::stats().allocated_bytes);
        }
    }

    // S25 handle-transfer leak evidence: the dying process's live handle count. A transferred
    // handle that survived process death, or a slot leaked by the transfer path, drifts this
    // number across repeated spawn/exit cycles.
    if cmdline_has("s25-handlecheck") {
        kprintln!("s25: exit handles={}", process.handles.lock().len());
    }
    // S21b DMA leak evidence: the free-frame count after every child exit. Consecutive exits
    // print the same number when allocation and release are balanced.
    if cmdline_has("s21-framecheck") {
        kprintln!("s21: frames free={}", frame::stats().free_bytes);
    }
    // S36 stack-reuse evidence: the fresh-allocation and cached-stack counters must return to
    // baseline across repeated spawn/exit cycles.
    if cmdline_has("s36-stackcheck") {
        let (heap_used, _) = crate::memory::heap::stats();
        let stats = crate::memory::frame::stats();
        kprintln!(
            "s36: stacks fresh={} cached={} heap={} frames={} allocated={}",
            crate::sched::thread::stack_fresh(),
            crate::sched::thread::stack_cached(),
            heap_used,
            stats.free_bytes,
            stats.allocated_bytes
        );
    }
    // S36 vfsd map/unmap red row: exit 88 records the baseline, exit 89 compares the allocated
    // frame bytes. The markers run around the fixture's vfsd pager map/unmap cycles; a leak keeps
    // allocated_bytes above the one-chunk tolerance and prints the forbidden `leak` line.
    if cmdline_has("s36-mapcheck") {
        let stats = crate::memory::frame::stats();
        if code == 88 {
            S36_MAP_BASE.store(stats.allocated_bytes, Ordering::Release);
            kprintln!(
                "s36: mapcheck base allocated={} pager={}",
                stats.allocated_bytes,
                crate::process::handle::pager_objects()
            );
        } else if code == 89 {
            let base = S36_MAP_BASE.load(Ordering::Acquire);
            let delta = stats.allocated_bytes.saturating_sub(base);
            kprintln!(
                "s36: mapcheck delta={} allocated={} pager={}",
                delta,
                stats.allocated_bytes,
                crate::process::handle::pager_objects()
            );
            if delta <= 64 * 1024 {
                kprintln!("s36: mapcheck ok");
            } else {
                kprintln!("s36: mapcheck leak delta={}", delta);
            }
        }
    }
    // S36 timeout-retention row: exit 90 records the live non-idle Thread count and the queued
    // timeout sleepers; exit 91 compares them after the bounded terminate-while-waiting churn.
    // A dead Thread retained by a timeout entry keeps both counters above the tolerance.
    if S36_TIMEOUTCHECK.load(Ordering::Acquire) {
        let live = crate::sched::thread::live_threads() as u64;
        let sleepers = crate::sched::sleepers_len() as u64;
        let reap = crate::sched::reap_len() as u64;
        let handles = crate::process::handle::thread_handles();
        let rq = crate::sched::runqueue_len();
        let current = crate::sched::exiting_current();
        let futex = crate::syscall::futex::waiters_len();
        let procq = wait_queue_len();
        let deadlive = dead_live_threads();
        if code == 90 {
            S36_TIMEOUT_LIVE.store(live, Ordering::Release);
            S36_TIMEOUT_SLEEPERS.store(sleepers, Ordering::Release);
            kprintln!(
                "s36: timeoutcheck base live={} sleepers={} reap={} handles={} rq={} current={} futex={} procq={} deadlive={}",
                live,
                sleepers,
                reap,
                handles,
                rq,
                current,
                futex,
                procq,
                deadlive
            );
        } else if code == 91 {
            let live_delta = live.saturating_sub(S36_TIMEOUT_LIVE.load(Ordering::Acquire));
            let sleepers_delta =
                sleepers.saturating_sub(S36_TIMEOUT_SLEEPERS.load(Ordering::Acquire));
            kprintln!(
                "s36: timeoutcheck delta live={} sleepers={} reap={} handles={} rq={} current={} futex={} procq={} deadlive={} live_delta={} sleepers_delta={}",
                live,
                sleepers,
                reap,
                handles,
                rq,
                current,
                futex,
                procq,
                deadlive,
                live_delta,
                sleepers_delta
            );
            if live_delta <= 8 && sleepers_delta <= 8 {
                kprintln!("s36: timeoutcheck ok");
            } else {
                kprintln!(
                    "s36: timeoutcheck leak live_delta={} sleepers_delta={}",
                    live_delta,
                    sleepers_delta
                );
            }
        }
    }
    // S36 lock/time churn: exit 90 records the baseline, exit 91 compares the allocated frame
    // bytes after the futex wake/timeout churn.
    if cmdline_has("s36-lockcheck") {
        let stats = crate::memory::frame::stats();
        if code == 90 {
            S36_LOCK_BASE.store(stats.allocated_bytes, Ordering::Release);
            kprintln!("s36: lockcheck base allocated={}", stats.allocated_bytes);
        } else if code == 91 {
            let base = S36_LOCK_BASE.load(Ordering::Acquire);
            let delta = stats.allocated_bytes.saturating_sub(base);
            kprintln!(
                "s36: lockcheck delta={} allocated={}",
                delta,
                stats.allocated_bytes
            );
            if delta <= 64 * 1024 {
                kprintln!("s36: lockcheck ok");
            } else {
                kprintln!("s36: lockcheck leak delta={}", delta);
            }
        }
    }
    // S36b process-object diagnostic: separate line so the stable s36 regex is unchanged.
    if paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s36-proccheck")
    {
        let (dead_handles, top_pid, top_count) = crate::process::handle::dead_process_handles();
        let (notices, dead_clients, dead_servers) = crate::ipc::router::close_notice_stats();
        let leaked = leaked_process_stats();
        let leaked_threads = crate::sched::thread::leaked_thread_objects();
        kprintln!(
            "s36: procs={} threads={} zombies={} proc_size={} thread_size={} lineage={} dead_handles={} top_pid={} top_count={} notices={} dead_clients={} dead_servers={} requests={} reap={} leaked={} ext1={} ext2={} ext3={} self_handles={} all_dead_handles={} leaked_threads={} file_refs={} request_refs={} thread_handles={} all_entries={} unique={} client_refs={} ctty_refs={} zombie_refs={} self_process={}",
            live_processes(),
            crate::sched::thread::live_threads(),
            ZOMBIES.lock().len(),
            core::mem::size_of::<Process>(),
            core::mem::size_of::<crate::sched::thread::Thread>(),
            crate::process::handle::lineage_nodes(),
            dead_handles,
            top_pid,
            top_count,
            notices,
            dead_clients,
            dead_servers,
            crate::ipc::live_requests(),
            crate::sched::reap_pending(),
            leaked[0],
            leaked[1],
            leaked[2],
            leaked[3],
            leaked[4],
            leaked[5],
            leaked[6],
            leaked[7],
            leaked[8],
            leaked[9],
            leaked[10],
            leaked[11],
            leaked[12],
            leaked[13],
            leaked[14],
            leaked[15]
        );
        kprintln!(
            "s36: leaked_tobj={} t_ext1={} t_ext2plus={} t_blocked={} t_ready={} t_dead={} t_token={} t_self={}",
            leaked_threads[0],
            leaked_threads[1],
            leaked_threads[2],
            leaked_threads[3],
            leaked_threads[4],
            leaked_threads[5],
            leaked_threads[6],
            leaked_threads[7]
        );
        let thread_holders = crate::sched::thread::thread_holder_stats();
        kprintln!(
            "s36: hold thr={} cur={} rq={} sleep={} reap={} live={} pwait={} futex={} handle={} multi={} unexp={} reqwait={}",
            thread_holders[0],
            thread_holders[1],
            thread_holders[2],
            thread_holders[3],
            thread_holders[4],
            thread_holders[5],
            thread_holders[6],
            thread_holders[7],
            thread_holders[8],
            thread_holders[9],
            thread_holders[10],
            thread_holders[11]
        );

        if leaked[0] > 0 && cmdline_has("s36-holders") {
            print_leaked_process_holders();
        }

        let holders = request_holder_stats();
        kprintln!(
            "s36: ipc client={} active={} queued={} top_pid={} top_client={} top_queue_pid={} top_queue={}",
            holders[0],
            holders[1],
            holders[2],
            holders[3],
            holders[4],
            holders[5],
            holders[6]
        );
        let (heap_used, heap_free) = crate::memory::heap::stats();
        let class = crate::memory::heap::class_stats(16);
        kprintln!(
            "s36: heap used={} free={} c3072_slabs={} c3072_used={} c3072_free={} req_size={} file_size={} cap_size={} evq_size={}",
            heap_used,
            heap_free,
            class.map_or(0, |stats| stats.slabs),
            class.map_or(0, |stats| stats.in_use),
            class.map_or(0, |stats| stats.free),
            core::mem::size_of::<crate::ipc::PendingRequest>(),
            core::mem::size_of::<crate::ipc::SchemeFile>(),
            core::mem::size_of::<crate::ipc::capture::Capture>(),
            core::mem::size_of::<crate::event::EventQueue>()
        );
        let opcodes = queue_opcode_stats();
        kprintln!(
            "s36: qop close={} dup={} open={} other={} top_queue_pid={}",
            opcodes[0],
            opcodes[1],
            opcodes[2],
            opcodes[3],
            opcodes[4]
        );
        let owner = queue_owner_state();
        kprintln!(
            "s36: qowner pid={} state={} last_syscall={} in_syscall={} wait_object={} threads={}",
            owner[0],
            owner[1],
            owner[2],
            owner[3],
            owner[4],
            owner[5]
        );
    }
}

/// Wake every wait-queue entry owned by a dying process before its objects are released.
///
/// A blocked thread holds the `Arc` of the object it waits on and a queue entry that keeps its
/// own `Arc<Thread>` alive.  Dropping the handle table alone therefore frees neither the object
/// nor the thread/stack: the queue still names the waiter and the waiter keeps the syscall frame
/// alive.  The sweep runs in the terminal process's state, before `ipc::on_process_exit` and the
/// handle-table replacement, and wakes the threads with `EIO`; `block_current` then observes
/// `exiting` and runs the normal thread-exit path.
///
/// The wait-queue lock is the innermost lock on every path here (`state` -> handles -> queue is
/// used only by this terminal path, which no syscall can race on the boot CPU), and every wake
/// releases the queue before taking the scheduler lock.
fn wake_process_waiters(process: &Arc<Process>) {
    if s194_trace() {
        kprintln!("s194: wake-owned pid={}", process.id);
    }
    // Process-owned queues.
    let _ = process.signal_waiters.wake_process(process.id);
    let _ = process.child_waiters.wake_process(process.id);
    let _ = process.scheme_waiters.wake_process(process.id);
    if s194_trace() {
        kprintln!("s194: wake-futex pid={}", process.id);
    }
    // Futex buckets are global.
    crate::syscall::futex::remove_process(process.id);
    if s194_trace() {
        kprintln!("s194: wake-sleepers pid={}", process.id);
    }
    // Per-CPU sleep lists hold an `Arc<Thread>` until the deadline.
    crate::sched::cancel_process_sleepers(process.id);
    if s194_trace() {
        kprintln!("s194: wake-handles pid={}", process.id);
    }

    // Resources reachable from the dying table.  A blocked syscall keeps its object `Arc`, so
    // the object is still live even after this table is replaced.  IRQ objects are collected and
    // retired after the table lock is released: deciding whether another live process shares one
    // needs the pid registry and another process's handle table.
    let mut irqs: Vec<Arc<crate::driver::irq::Irq>> = Vec::new();
    let mut pipes: Vec<Arc<crate::process::pipe::PipeEnd>> = Vec::new();
    let mut duplexes: Vec<Arc<crate::process::duplex::DuplexEnd>> = Vec::new();
    {
        let handles = process.handles.lock();
        handles.for_each_live(|_, object, _, _| match object {
            Object::Process(target) => {
                // The dying process had a thread blocked in PROC_WAIT on this target.
                let _ = target.waiters.wake_process(process.id);
            }
            Object::Thread(thread) => {
                // A helper thread may be in a pure scheduler sleep; a queue waiter is already
                // removed above.  The wake is harmless when the thread is ready or already gone.
                let _ = crate::sched::wake(Arc::clone(thread), None, Errno::EIO.to_ret());
            }
            Object::Irq(irq) => {
                irq.wake_process(process.id);
                irqs.push(Arc::clone(irq));
            }
            Object::Pipe(end) => {
                end.wake_process(process.id);
                pipes.push(Arc::clone(end));
            }
            Object::Duplex(end) => {
                end.wake_process(process.id);
                duplexes.push(Arc::clone(end));
            }
            Object::Memory(memory) => {
                let _ = memory.page_waiters().wake_process(process.id);
            }
            _ => {}
        });
    }
    if s194_trace() {
        kprintln!("s194: wake-processes pid={}", process.id);
    }
    // A thread of the dying process may wait on another live process's queue through a pid, not
    // a handle: `PROC_WAIT_EX`/`waitpid` keeps only the child pid, and libc closes the fork
    // handle. Sweep every live process's queues by waiter process id so that thread is woken and
    // its `Waiter` entry (which holds an `Arc<Thread>`) is removed. FreeBSD `kern_wait4` and
    // NetBSD `kern_lwp.c` abort a killed waiter's sleep queue at process exit.
    for other in processes() {
        if Arc::ptr_eq(&other, process) {
            continue;
        }
        let _ = other.waiters.wake_process(process.id);
        let _ = other.child_waiters.wake_process(process.id);
        let _ = other.signal_waiters.wake_process(process.id);
        let _ = other.scheme_waiters.wake_process(process.id);
    }
    if s194_trace() {
        kprintln!("s194: wake-all-queues pid={}", process.id);
    }
    // Object queues (pipe, duplex, memory page waiters, console, record locks) are not reachable
    // from the dying handle table; the global queue registry reaches every live queue.
    let _ = crate::sched::wait::WaitQueue::wake_all_queues_for_process(process.id);
    if s194_trace() {
        kprintln!("s194: wake-objects pid={}", process.id);
    }
    for irq in irqs {
        if !irq_held_elsewhere(process, &irq) {
            irq.retire();
        }
    }
    let mut retired_pipe: Option<Arc<crate::process::pipe::PipeEnd>> = None;
    for pipe in pipes {
        let duplicate = retired_pipe
            .as_ref()
            .is_some_and(|retired| retired.same_pipe(&pipe));
        if !duplicate && !pipe_held_elsewhere(process, &pipe) {
            pipe.retire();
            retired_pipe = Some(pipe);
        }
    }
    let mut retired_duplex: Option<Arc<crate::process::duplex::DuplexEnd>> = None;
    for duplex in duplexes {
        let duplicate = retired_duplex
            .as_ref()
            .is_some_and(|retired| retired.same_pair(&duplex));
        if !duplicate && !duplex_held_elsewhere(process, &duplex) {
            duplex.retire();
            retired_duplex = Some(duplex);
        }
    }
}

/// True when a live process other than `owner` still has a handle to the same duplex pair.
fn duplex_held_elsewhere(
    owner: &Arc<Process>,
    duplex: &Arc<crate::process::duplex::DuplexEnd>,
) -> bool {
    let registry = PID_REGISTRY.lock();
    for (id, weak) in registry.iter() {
        if *id == owner.id {
            continue;
        }
        let Some(other) = weak.upgrade() else {
            continue;
        };
        let table = other.handles.lock();
        let mut found = false;
        table.for_each_live(|_, object, _, _| {
            if let Object::Duplex(candidate) = object
                && candidate.same_pair(duplex)
            {
                found = true;
            }
        });
        if found {
            return true;
        }
    }
    false
}

/// True when a live process other than `owner` still has a handle to the same pipe.
fn pipe_held_elsewhere(owner: &Arc<Process>, pipe: &Arc<crate::process::pipe::PipeEnd>) -> bool {
    let registry = PID_REGISTRY.lock();
    for (id, weak) in registry.iter() {
        if *id == owner.id {
            continue;
        }
        let Some(other) = weak.upgrade() else {
            continue;
        };
        let table = other.handles.lock();
        let mut found = false;
        table.for_each_live(|_, object, _, _| {
            if let Object::Pipe(candidate) = object
                && candidate.same_pipe(pipe)
            {
                found = true;
            }
        });
        if found {
            return true;
        }
    }
    false
}

/// True when a live process other than `owner` still has a handle to `irq`.
///
/// An `Arc` retained only by an abandoned syscall frame is not a live owner: the thread can never
/// run again, so the hardware claim must be released even though that reference still exists.
fn irq_held_elsewhere(owner: &Arc<Process>, irq: &Arc<crate::driver::irq::Irq>) -> bool {
    let registry = PID_REGISTRY.lock();
    for (id, weak) in registry.iter() {
        if *id == owner.id {
            continue;
        }
        let Some(other) = weak.upgrade() else {
            continue;
        };
        let table = other.handles.lock();
        let mut found = false;
        table.for_each_live(|_, object, _, _| {
            if let Object::Irq(candidate) = object
                && Arc::ptr_eq(candidate, irq)
            {
                found = true;
            }
        });
        if found {
            return true;
        }
    }
    false
}

/// Set the terminal state exactly once: exit code, wake every waiter, run the teardown.
///
/// Returns false when the process was already terminal (no resurrection, no second teardown).
fn terminate_once(process: &Arc<Process>, code: i32, own_context: bool) -> bool {
    let thread_id = if own_context {
        crate::sched::with_current_thread(|thread| thread.id)
    } else {
        None
    };
    // Snapshot the final resident footprint while the address space still exists. This runs
    // before the critical section (the VMA walk allocates) and before `notify_parent`, so the
    // reaped-child maxrss fold sees the completed footprint. The stack fault that forced the
    // earlier removal was the inlined CmdLine parser in `teardown`, now gone.
    process.update_maxrss();
    // The state/wake graph takes the per-CPU scheduler lock through `sched::wake`. The syscall
    // path now runs with IF enabled, so mask interrupts for this lock/wake section; otherwise a
    // timer tick on the same CPU can spin on the scheduler lock held here. The long address-space
    // release below stays interruptible so a target CPU can take a TLB IPI.
    if s194_trace() {
        kprintln!("s194: terminate pid={} own={}", process.id, own_context);
    }
    let irq = crate::sync::critical();
    let mut state = process.state.lock();
    if *state == ProcessState::Exited {
        return false;
    }
    let code = match process.pending_exec.lock().request_exit(thread_id, code) {
        exec::ExitDecision::Teardown(code) => code,
        exec::ExitDecision::Deferred => return true,
        exec::ExitDecision::AlreadyRequested => return false,
    };
    // Publish the strong zombie reference before `Exited` becomes visible, so a wait that sees
    // the state can always find the status even if the parent already closed its handle.
    ZOMBIES.lock().push(Arc::clone(process));
    {
        let _authority = exec::EXEC_AUTHORITY.lock();
        *state = ProcessState::Exited;
        process.exit_code.store(code, Ordering::Release);
        process.exiting.store(true, Ordering::Release);
    }
    crate::syscall::dtrace::context::exiting(process, code);
    process.stop_signal.store(0, Ordering::Release);
    process.continued.store(false, Ordering::Release);
    // A user thread of this process may still be running on another CPU. Ask every other CPU to
    // reschedule so it observes `exiting` at its next scheduling point instead of returning to
    // user mode. The local CPU handles its own threads through the normal exit path.
    crate::sched::request_reschedule_all(crate::sched::smp::percpu::this_cpu());
    // `state` is no longer needed: the process is terminal and published. Drop it before the
    // quiesce wait so a sibling in a syscall cannot block on a lock this thread holds.
    drop(state);
    crate::syscall::record_lock::release_process(process.id);
    if own_context
        && cmdline_has("s17-exit-order")
        && process.command.lock().as_str() == "s890-exit-order"
    {
        exit_order_hold();
    }
    // FreeBSD `exit1`/NetBSD `exit_lwps`: every sibling stops before the process releases its
    // address space or signals its parent. The other CPUs have the reschedule request before this
    // wait; the per-CPU slot lock makes the terminal check and `current` publish atomic, so no
    // sibling can be switched in once the scan finds none.
    crate::sched::quiesce_process(process);
    if s194_trace() {
        kprintln!("s194: after-quiesce pid={}", process.id);
    }
    let reparent_examined = reparent_children(process);
    if s194_trace() {
        kprintln!("s194: after-reparent pid={}", process.id);
    }
    robust::walk_process(process);
    if s194_trace() {
        kprintln!("s194: after-robust pid={}", process.id);
    }
    wake_process_waiters(process);
    if s194_trace() {
        kprintln!("s194: after-wake-waiters pid={}", process.id);
    }
    if s194_trace() {
        kprintln!("s194: after-proc-waiters pid={}", process.id);
    }
    crate::process::tty::hangup_session_leader(process);
    if s194_trace() {
        kprintln!("s194: after-tty pid={}", process.id);
    }
    if s194_trace() {
        kprintln!("s194: before-teardown pid={}", process.id);
    }
    drop(irq);
    process.note_reparent_examined(u32::try_from(reparent_examined).unwrap_or(u32::MAX));
    teardown(process, code, own_context);
    let sid = process.ids.lock().sid;
    let release_examined = crate::process::session::release(sid, process.id);
    process.note_release_examined(u32::try_from(release_examined).unwrap_or(u32::MAX));
    wait_evidence(process);
    // Exited/exiting stops execution and IPC admission; it is not proof of resource retirement.
    // Publish waitability under the same lock PROC_WAIT uses to check and enqueue, so there is
    // no missed wake. NetBSD exit1 closes descriptors and vmspace before publishing SZOMB.
    {
        let _irq = crate::sync::critical();
        let _state = process.state.lock();
        process.exit_ready.store(true, Ordering::Release);
    }
    let _ = process.waiters.wake_all();
    ipc::report_exit(process);
    // FreeBSD `exit1` notifies the parent only after `vmspace_exit` and the descriptor release.
    // Publishing the exit first would let the parent start its own teardown while this process
    // is still releasing its address space and handle table, and the two teardowns would contend
    // on the shared wait/queue locks in `wake_process_waiters`.
    notify_parent(process, true);
    crate::event::notify_source(Arc::as_ptr(process) as usize as u64);
    if s194_trace() {
        kprintln!("s194: after-event pid={}", process.id);
    }
    true
}

/// Deterministic S17 regression barrier: stop after terminal publication but before VM/handle
/// retirement. The fixture shares this prefaulted anonymous control page with its controller.
/// Like VF13's completion barrier, it is boot-token gated and bounded, never active in products.
fn exit_order_hold() {
    let Ok(flag) = raven_usercopy::UserSlice::new(0x6600_0000, 4) else {
        return;
    };
    if crate::usercopy::copy_to_user(flag, &1u32.to_le_bytes()).is_err() {
        return;
    }
    kprintln!("s17: exit retirement held");
    for _ in 0..100_000_000u64 {
        let Ok(release) = raven_usercopy::UserSlice::new(0x6600_0004, 4) else {
            return;
        };
        let mut bytes = [0u8; 4];
        if crate::usercopy::copy_from_user(&mut bytes, release).is_ok()
            && u32::from_le_bytes(bytes) != 0
        {
            return;
        }
        core::hint::spin_loop();
    }
    kprintln!("s17: exit retirement barrier expired");
}

/// Process-wide `EXIT`: terminate every thread, tear down once, then exit the caller.
///
/// Other threads of the process never run user code again: `terminate_once` waits in
/// [`crate::sched::quiesce_process`] until every sibling is off-CPU before any release, and a
/// woken thread re-checks `exiting` before returning to user mode.
pub fn exit_process(code: i32) -> ! {
    if let Some(process) = current() {
        let _ = robust::walk_thread();
        let _ = terminate_once(&process, code, true);
    }
    crate::sched::exit_thread(code)
}

/// Authorized termination of `target` by a caller holding a `SIGNAL` process handle.
///
/// A terminal process returns `ESRCH` (already exiting); the caller's rights check happens in
/// the syscall layer.
pub fn terminate(target: &Arc<Process>, code: i32) -> Result<(), Errno> {
    if terminate_once(target, code, false) {
        Ok(())
    } else {
        Err(Errno::ESRCH)
    }
}

/// Reap a process that was created but never started.
///
/// Such a process has no threads and can never run, so `PROC_WAIT` on it completes at once; the
/// terminal state and teardown are the same as any other exit (`Created` -> `Exited`).
pub fn reap_unstarted(target: &Arc<Process>) -> Result<i32, Errno> {
    let code = {
        let state = target.state.lock();
        if *state != ProcessState::Created {
            return Err(Errno::EBUSY);
        }
        target.exit_code.load(Ordering::Acquire)
    };
    let _ = terminate_once(target, code, false);
    Ok(code)
}

/// Mark the current process exited and release its resources (last-thread path).
///
/// PID 1 follows the C5 test-exit protocol and never returns; a child process returns to the
/// scheduler after its address space has been switched away from.
pub fn notify_exit(code: i32) {
    let Some(process) = current() else {
        kprintln!("init exited ({code})");
        if crate::log::test_exit() {
            crate::boot::exit_qemu(if code == 0 { 0x10 } else { 0x11 });
        }
        crate::arch::halt()
    };
    let _ = terminate_once(&process, code, true);
}

/// Terminate the calling process (`EXIT`).
pub fn exit_current(code: i32) -> ! {
    exit_process(code)
}

/// Try to resolve a user page fault. Returns true when the faulting instruction can be retried.
///
/// This is the legacy entry point for the usercopy fixup path and the aarch64 vectors; both
/// reach it for a write or for the only arch-specific COW resolution they support. The x86-64
/// exception entry uses [`handle_page_fault_access`] so a read-only VMA write is rejected
/// instead of paged in.
pub fn handle_page_fault(cr2: u64) -> bool {
    resolve_page_fault(cr2, raven_pager::FaultAccess::Write, false).is_ok()
}

/// Resolve a user page fault with the faulting access kind.
///
/// x86-64 passes the page-fault W/R bit; AArch64 passes `ESR_EL1.ISS.WnR` after
/// [`raven_esr::DataAbort::page_resolvable`] has accepted the fault class. The address-space
/// lock is released before a pager PageIn wait (C18); the pager service re-acquires it after the
/// supply to map the page.
pub fn handle_page_fault_access(cr2: u64, access: raven_pager::FaultAccess) -> bool {
    // An interrupted PageIn has no terminal VM fault. The exception return can
    // deliver the pending signal and retry the instruction after the handler.
    matches!(
        resolve_page_fault(cr2, access, true),
        Ok(()) | Err(Errno::EINTR)
    )
}

/// Prepare the validated syscall buffer without holding a lock across pager service.
/// The operation supplies the range; the eventual copy or pin still revalidates it.
pub(crate) fn prepare_user_buffer(slice: UserSlice, write: bool) -> Result<(), Errno> {
    if slice.is_empty() {
        return Ok(());
    }
    let process = current().ok_or(Errno::ESRCH)?;
    let access = if write {
        raven_pager::FaultAccess::Write
    } else {
        raven_pager::FaultAccess::Read
    };
    slice.visit_pages(|page| {
        loop {
            let present = {
                let mut slot = process.address_space.lock();
                slot.as_mut()
                    .ok_or(Errno::EFAULT)?
                    .user_copy_page_ready(page, write)?
            };
            if present {
                return Ok(());
            }
            if let Err(error) = resolve_page_fault(page, access, true) {
                // This is a syscall copy error, not an instruction fault to deliver as SIGBUS.
                let _ = take_fault_kind();
                return Err(error);
            }
            // A pager reply may install a private source read-only first; repeat until the
            // current mapping grants the requested access, or return its permission error.
        }
    })
}

/// Page-fault handlers enter with interrupts masked on both architectures. The address-space
/// lock is a raw spin mutex and may wait for another CPU; keep the handler interruptible while
/// it waits so this CPU can still take an SMP TLB shootdown and acknowledge it. The original
/// interrupt state is restored when the handler returns, and the per-CPU x86 diagnostic is
/// cleared on every exit.
struct PageFaultGuard(u64);

impl PageFaultGuard {
    fn new() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            let flags = crate::arch::x86_64::ap_start::save_and_disable_local_interrupts();
            crate::arch::x86_64::ap_start::enable_local_interrupts();
            crate::sched::smp::percpu::note_page_fault(true);
            Self(flags)
        }
        #[cfg(target_arch = "aarch64")]
        {
            let flags = crate::sync::disable_interrupts();
            // SAFETY: the exception vectors and GIC are installed before user faults can run.
            unsafe { crate::sync::enable_interrupts() };
            Self(flags)
        }
    }
}

impl Drop for PageFaultGuard {
    fn drop(&mut self) {
        #[cfg(target_arch = "x86_64")]
        crate::sched::smp::percpu::note_page_fault(false);
        crate::sync::restore_interrupts(self.0);
    }
}

fn resolve_page_fault(
    cr2: u64,
    access: raven_pager::FaultAccess,
    interruptible: bool,
) -> Result<(), Errno> {
    let _fault = if interruptible {
        Some(PageFaultGuard::new())
    } else {
        // A usercopy fixup still holds the kernel-side critical state; keep it non-preemptible.
        None
    };
    crate::sched::smp::percpu::note_page_fault_phase(1);
    let Some(process) = current() else {
        return Err(Errno::EFAULT);
    };
    let outcome = {
        crate::sched::smp::percpu::note_page_fault_phase(2);
        let mut guard = process.address_space.lock();
        crate::sched::smp::percpu::note_page_fault_phase(3);
        // Only the lock wait needs to be interruptible. Keep the actual fault resolution
        // non-preemptible while the address-space state is locked, then restore IF after the
        // lock is released.
        let hold = crate::sync::critical();
        let (outcome, pending) = match guard.as_mut() {
            Some(address_space) => {
                crate::sched::smp::percpu::note_page_fault_phase(4);
                match address_space.resolve_fault(cr2, access) {
                    Ok((range, minor)) => (Ok(minor), range),
                    Err(error) => (Err(error), None),
                }
            }
            None => {
                drop(guard);
                drop(hold);
                return Err(Errno::EFAULT);
            }
        };
        drop(guard);
        drop(hold);
        // The shootdown must not run while the address-space lock is held: a sibling thread of
        // this process spins on that lock with interrupts masked and could never take the SGI.
        if let Some((start, len)) = pending {
            let _ = crate::sched::smp::shootdown::flush_range(start, len);
        }
        outcome
    };
    crate::sched::smp::percpu::note_page_fault_phase(5);
    // Anonymous first-touch can consume memory indefinitely without a
    // syscall. A kernel usercopy fault can still hold unrelated locks.
    if interruptible {
        crate::syscall::file_backing::reclaim();
    }
    match outcome {
        // `minor` is set by the address space only when the fault installed or made accessible a
        // page without object I/O (zero fill, present object page, or a COW/private copy):
        // NetBSD `uvmfault_anonget`/case-2 increments `ru_minflt` at exactly this success point.
        // A stale translation that only needed a shootdown is not a fault the donor counts.
        Ok(minor) => {
            if minor {
                process.usage.minflt.fetch_add(1, Ordering::AcqRel);
            }
            Ok(())
        }
        Err(crate::memory::uspace::FaultError::Pager(fault)) if interruptible => {
            crate::sched::smp::percpu::note_page_fault_phase(6);
            let resolved = crate::memory::pager::service(&process, fault);
            crate::sched::smp::percpu::note_page_fault_phase(7);
            resolved
        }
        Err(_) => Err(Errno::EFAULT),
    }
}

/// Take the current thread's terminal pager fault kind; zero when the fault was not terminal.
pub fn take_fault_kind() -> u32 {
    use core::sync::atomic::Ordering;
    crate::sched::current_thread()
        .map(|thread| thread.fault_kind.swap(0, Ordering::AcqRel))
        .unwrap_or(0)
}

/// Terminate the current process because of a user page fault.
pub fn page_fault(cr2: u64, rip: u64) -> ! {
    let (path, command, pid, ppid, sig_entry, last_syscall, last_pc, user_entry, user_stack) =
        match current() {
            Some(process) => {
                let ids = *process.ids.lock();
                let thread = crate::sched::current_thread();
                let sig_entry = thread
                    .as_ref()
                    .map_or(0, |thread| thread.signal_entry.load(Ordering::Acquire));
                (
                    process.path.clone(),
                    process.command.lock().clone(),
                    process.id,
                    ids.ppid,
                    sig_entry,
                    process.last_syscall.load(Ordering::Acquire),
                    process.last_pc.load(Ordering::Acquire),
                    thread.as_ref().map_or(0, |thread| thread.user_entry),
                    thread.as_ref().map_or(0, |thread| thread.user_stack),
                )
            }
            None => (String::new(), String::new(), 0, 0, 0, 0, 0, 0, 0),
        };
    // K495 rev180: the fault address alone does not identify the process or the instruction that
    // caused it. The SIG_SETUP entry is the caller address the kernel would resume a delivered
    // signal at; printing it with the fault RIP distinguishes a bad child exit from a bad signal
    // resume (Ken's SIG_SETUP class). The last syscall number and its user PC separate a startup
    // control-transfer fault from a libc/syscall-return fault (S752-4a).
    // S752-4a probe: the exception frame for an interrupt from ring 3 lands at the top of the
    // current kernel stack (TSS rsp0 = kernel_stack_top). Read the interrupted user rsp and dump
    // the return-address words under it so a zero-RIP control transfer can be mapped to its
    // caller.
    let mut user_rsp = 0u64;
    let mut fault_frame_rdi = 0u64;
    let mut fault_frame_rip = 0u64;
    let mut read_base = 0u64;
    let mut words = [0u64; 8];
    let mut stack_read = Err(Errno::EFAULT);
    let mut running_cr3 = 0u64;
    let mut thread_cr3 = 0u64;
    if let Some(thread) = crate::sched::current_thread() {
        running_cr3 = crate::sched::context::read_cr3();
        thread_cr3 = thread.cr3();
        let frame_base = thread.kernel_stack_top.saturating_sub(176);
        // SAFETY: the kernel stack is mapped and the ISR frame occupies its top 176 bytes; the
        // address is aligned and readable in kernel mode.
        user_rsp =
            unsafe { core::ptr::read_volatile(frame_base.saturating_add(160) as *const u64) };
        // SAFETY: `frame_base` is the top-of-stack ISR frame; the rdi slot is inside it and the
        // address is aligned and readable in kernel mode.
        fault_frame_rdi =
            unsafe { core::ptr::read_volatile(frame_base.saturating_add(72) as *const u64) };
        // SAFETY: the same ISR frame holds the interrupted RIP at this fixed offset.
        fault_frame_rip =
            unsafe { core::ptr::read_volatile(frame_base.saturating_add(136) as *const u64) };
        read_base = user_rsp.saturating_sub(16);
        let bytes = unsafe {
            // SAFETY: `words` is a live array; the byte view covers exactly its size.
            core::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), size_of::<[u64; 8]>())
        };
        if let Ok(slice) = UserSlice::new(read_base, bytes.len() as u64) {
            stack_read = copy_from_user(bytes, slice);
        }
    }
    kprintln!(
        "process: {} command={} pid={} ppid={} killed by page fault at 0x{:x} rip=0x{:x} sig_entry=0x{:x} last_syscall={} last_pc=0x{:x} user_entry=0x{:x} user_stack=0x{:x} fault_rsp=0x{:x} fault_rdi=0x{:x} fault_frame_rip=0x{:x} read_base=0x{:x} cr3=0x{:x} thread_cr3=0x{:x} stack_read={:?} stack={:x?}",
        path,
        command,
        pid,
        ppid,
        cr2,
        rip,
        sig_entry,
        last_syscall,
        last_pc,
        user_entry,
        user_stack,
        user_rsp,
        fault_frame_rdi,
        fault_frame_rip,
        read_base,
        running_cr3,
        thread_cr3,
        stack_read,
        words
    );
    exit_current(-11)
}

/// Terminate the current process because of another user exception.
pub fn user_exception(vector: usize) -> ! {
    let path = current().map_or_else(String::new, |process| process.path.clone());
    kprintln!("process: {} killed by exception {}", path, vector);
    exit_current(-11)
}

/// A syscall returned to a non-canonical user instruction pointer.
#[cfg(target_arch = "x86_64")]
pub fn bad_sysret(rip: u64) -> ! {
    let path = current().map_or_else(String::new, |process| process.path.clone());
    kprintln!(
        "process: {} killed by non-canonical sysret rip 0x{:x}",
        path,
        rip
    );
    exit_current(-11)
}

const _: () = {
    assert!(PAGE == 4096);
    assert!(USER_STACK_SIZE == 256 * 1024);
    // S192: `new_empty_process` builds `Process` as a stack temporary on the syscall-entry
    // stack. The boxed `CaptureSlots` keeps the value at 1552 bytes after S923 adds the 17th
    // rlimit slot; inlining the 1056-byte slot bitmap takes it to 2568 and enlarges the create
    // frame towards the guard. FreeBSD keeps this state in the heap-allocated `struct proc`
    // (`proc_alloc`), so pin the bound at compile time as well as in the spawn-loop qtest.
    const _: () = {
        #[cfg(not(feature = "boot-modules"))]
        assert!(core::mem::size_of::<Process>() <= 1552);
        // The signed-module build adds a metadata Arc and one opaque helper pointer.
        #[cfg(feature = "boot-modules")]
        assert!(core::mem::size_of::<Process>() <= 1576);
    };
};

#[cfg(test)]
#[path = "mod_ut.rs"]
mod tests;

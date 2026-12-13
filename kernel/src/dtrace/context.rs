// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Scalar request and thread scope metadata; application trace IDs are never selection authority.

use super::{capture, model::capture::CaptureRecord};
use core::sync::atomic::Ordering;

#[derive(Clone, Copy, Default)]
pub(crate) struct Tag {
    pub generation: u64,
    pub root: u64,
    pub id: u64,
    pub kind: u8,
}

#[derive(Clone, Copy)]
pub(crate) struct RequestTrace {
    pub generation: u64,
    pub record: CaptureRecord,
}

impl RequestTrace {
    pub const EMPTY: Self = Self {
        generation: 0,
        record: CaptureRecord::EMPTY,
    };
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ThreadTrace {
    pub active: Tag,
    pub active_parent: Tag,
    pub handler: Tag,
    pub cookie: u64,
    pub handle: u32,
    pub block_op: u32,
    pub block_phase: u8,
    pub wait_parent: Tag,
    pub wait_reason: u32,
    pub parked: Option<(u64, CaptureRecord)>,
}

pub(crate) fn role(process: &crate::process::Process) -> u8 {
    let value = process.dtrace_role.load(Ordering::Acquire);
    if value <= 5 { value } else { 0 }
}

fn live(tag: Tag) -> bool {
    capture::accepts(tag.generation)
}

pub(crate) fn thread_tag(thread: &crate::sched::thread::Thread) -> Tag {
    let trace = thread.dtrace.lock();
    if live(trace.active) {
        trace.active
    } else if live(trace.handler) {
        trace.handler
    } else {
        Tag::default()
    }
}

pub(crate) fn stamp(
    client: &crate::process::Process,
    server: &crate::process::Process,
    tid: u32,
    id: u64,
    op: u32,
) -> RequestTrace {
    if !capture::enabled() || capture::is_owner(client.id) || matches!(op, 4 | 5) {
        return RequestTrace::EMPTY;
    }
    let _guard = crate::sync::critical();
    let generation = capture::generation();
    let parent = crate::sched::with_current_thread(thread_tag).unwrap_or_default();
    let parent = if parent.generation == generation {
        parent
    } else {
        Tag::default()
    };
    let root = if parent.generation == generation && generation != 0 {
        parent.root
    } else if capture::seed_request(server) {
        capture::node_id()
    } else {
        return RequestTrace::EMPTY;
    };
    if root == 0 || capture::generation() != generation {
        return RequestTrace::EMPTY;
    }
    RequestTrace {
        generation,
        record: CaptureRecord {
            root,
            id,
            parent: parent.id,
            parent_kind: parent.kind,
            pid: client.id,
            tid,
            peer_pid: server.id,
            role: role(client),
            peer_role: role(server),
            op,
            ..CaptureRecord::EMPTY
        },
    }
}

pub(crate) fn request_event(trace: RequestTrace, kind: u16, tid: u32, status: i32, aux: u8) {
    if trace.generation == 0 {
        return;
    }
    let mut record = trace.record;
    record.kind = kind;
    record.peer_tid = tid;
    record.status = status;
    record.aux = aux;
    capture::emit(trace.generation, record);
}

pub(crate) fn syscall_enter(number: usize) {
    if !capture::enabled() || matches!(number, 0x68 | 0x69) {
        return;
    }
    crate::sched::with_current_thread(|thread| {
        if !thread.user {
            return;
        }
        let generation = capture::generation();
        let parent = thread_tag(thread);
        let parent = if parent.generation == generation {
            parent
        } else {
            Tag::default()
        };
        if parent.generation == 0 && !capture::selected(&thread.process) {
            return;
        }
        if capture::generation() != generation {
            return;
        }
        let id = capture::node_id();
        if id == 0 {
            return;
        }
        let tag = Tag {
            generation,
            root: if parent.generation != 0 {
                parent.root
            } else {
                id
            },
            id,
            kind: 1,
        };
        thread.dtrace.lock().active = tag;
        thread.dtrace.lock().active_parent = parent;
        capture::emit(
            tag.generation,
            CaptureRecord {
                root: tag.root,
                id,
                parent: parent.id,
                parent_kind: parent.kind,
                pid: thread.process.id,
                tid: thread.tid,
                role: role(&thread.process),
                op: number as u32,
                kind: 1,
                ..CaptureRecord::EMPTY
            },
        );
    });
}

pub(crate) fn syscall_return(number: usize, result: &Result<usize, raven_abi::errno::Errno>) {
    if !capture::enabled() || matches!(number, 0x68 | 0x69) {
        return;
    }
    crate::sched::with_current_thread(|thread| {
        let (tag, parent) = {
            let mut trace = thread.dtrace.lock();
            let tag = trace.active;
            let parent = trace.active_parent;
            trace.active = if parent.kind == 2 {
                Tag::default()
            } else {
                parent
            };
            trace.active_parent = Tag::default();
            (tag, parent)
        };
        // A terminal caller unwinds its blocking syscall to drop owned references,
        // then exit_if_terminal retires it; it never returns to user mode.
        if !live(tag) || thread.process.exiting.load(Ordering::Acquire) {
            return;
        }
        capture::emit(
            tag.generation,
            CaptureRecord {
                root: tag.root,
                id: tag.id,
                parent: parent.id,
                parent_kind: parent.kind,
                pid: thread.process.id,
                tid: thread.tid,
                role: role(&thread.process),
                op: number as u32,
                kind: 2,
                status: result.as_ref().err().map_or(0, |error| i32::from(error.0)),
                ..CaptureRecord::EMPTY
            },
        );
    });
}

#[derive(Clone, Copy, Default)]
pub(crate) struct WaitScope {
    parent: Tag,
    reason: u32,
}

pub(crate) fn wait_for(tag: Tag, reason: u32) -> WaitScope {
    if !capture::enabled() {
        return WaitScope::default();
    }
    crate::sched::with_current_thread(|thread| {
        let mut trace = thread.dtrace.lock();
        let saved = WaitScope {
            parent: trace.wait_parent,
            reason: trace.wait_reason,
        };
        trace.wait_parent = tag;
        trace.wait_reason = reason;
        saved
    })
    .unwrap_or_default()
}

pub(crate) fn wait_restore(saved: WaitScope) {
    if !capture::enabled() {
        return;
    }
    crate::sched::with_current_thread(|thread| {
        let mut trace = thread.dtrace.lock();
        trace.wait_parent = saved.parent;
        trace.wait_reason = saved.reason;
    });
}

pub(crate) fn request_tag(request: RequestTrace) -> Tag {
    Tag {
        generation: request.generation,
        root: request.record.root,
        id: request.record.id,
        kind: 2,
    }
}

/// Called under the existing waiter block lock, after both final early-wake checks.
pub(crate) fn park(thread: &crate::sched::thread::Thread) {
    if !capture::enabled() {
        return;
    }
    let active = thread_tag(thread);
    let mut trace = thread.dtrace.lock();
    let parent = if live(trace.wait_parent) {
        trace.wait_parent
    } else {
        active
    };
    if !live(parent) {
        trace.parked = None;
        return;
    }
    let id = capture::node_id();
    if id == 0 {
        return;
    }
    let record = CaptureRecord {
        id,
        root: parent.root,
        parent: parent.id,
        parent_kind: parent.kind,
        pid: thread.process.id,
        tid: thread.tid,
        role: role(&thread.process),
        kind: 9,
        op: if live(trace.wait_parent) {
            trace.wait_reason
        } else {
            4
        },
        detail: thread.block_token.load(Ordering::SeqCst),
        ..CaptureRecord::EMPTY
    };
    trace.parked = Some((parent.generation, record));
    drop(trace);
    capture::emit(parent.generation, record);
}

/// Called only at a successful Blocked -> Ready edge while scheduler locks are held.
pub(crate) fn ready(thread: &crate::sched::thread::Thread, status: isize) {
    wait_event(thread, 10, status);
}

pub(crate) fn resumed(thread: &crate::sched::thread::Thread, status: isize) {
    if !capture::enabled() {
        return;
    }
    wait_event(thread, 11, status);
    thread.dtrace.lock().parked = None;
}

fn wait_event(thread: &crate::sched::thread::Thread, kind: u16, status: isize) {
    if !capture::enabled() {
        return;
    }
    let parked = thread.dtrace.lock().parked;
    if let Some((generation, mut record)) = parked {
        record.kind = kind;
        record.status = if status == 0 {
            0
        } else if (-4095..0).contains(&status) {
            status.saturating_neg() as i32
        } else {
            return;
        };
        capture::emit(generation, record);
    }
}

pub(crate) struct PagerScope {
    old: Tag,
    old_parent: Tag,
    tag: Tag,
    record: CaptureRecord,
    finished: core::cell::Cell<bool>,
}

impl PagerScope {
    pub fn begin(op: u32, object: u64) -> Self {
        let mut scope = Self {
            old: Tag::default(),
            old_parent: Tag::default(),
            tag: Tag::default(),
            record: CaptureRecord::EMPTY,
            finished: core::cell::Cell::new(false),
        };
        if !capture::enabled() {
            return scope;
        }
        crate::sched::with_current_thread(|thread| {
            let generation = capture::generation();
            let parent = thread_tag(thread);
            let parent = if parent.generation == generation {
                parent
            } else {
                Tag::default()
            };
            if parent.generation == 0
                && !capture::selected(&thread.process)
                && !capture::boot_mode()
            {
                return;
            }
            if capture::generation() != generation {
                return;
            }
            let id = capture::node_id();
            if id == 0 {
                return;
            }
            let mut trace = thread.dtrace.lock();
            scope.old = trace.active;
            scope.old_parent = trace.active_parent;
            scope.tag = Tag {
                generation,
                root: if parent.generation != 0 {
                    parent.root
                } else {
                    id
                },
                id,
                kind: 3,
            };
            trace.active = scope.tag;
            trace.active_parent = parent;
            scope.record = CaptureRecord {
                root: scope.tag.root,
                id,
                parent: parent.id,
                parent_kind: parent.kind,
                detail: object,
                pid: thread.process.id,
                tid: thread.tid,
                role: role(&thread.process),
                op,
                kind: 12,
                ..CaptureRecord::EMPTY
            };
            drop(trace);
            capture::emit(scope.tag.generation, scope.record);
        });
        scope
    }

    pub fn branch(&self, branch: u8) {
        let mut record = self.record;
        record.kind = 13;
        record.aux = branch;
        capture::emit(self.tag.generation, record);
    }

    pub fn tag(&self) -> Tag {
        self.tag
    }

    pub fn finish(&self, outcome: u8, status: i32) {
        if self.finished.replace(true) {
            return;
        }
        let mut record = self.record;
        record.kind = 14;
        record.aux = outcome;
        record.status = status;
        capture::emit(self.tag.generation, record);
    }
}

impl Drop for PagerScope {
    fn drop(&mut self) {
        if self.tag.generation == 0 {
            return;
        }
        crate::sched::with_current_thread(|thread| {
            let mut trace = thread.dtrace.lock();
            if trace.active.id == self.tag.id && trace.active.generation == self.tag.generation {
                trace.active = self.old;
                trace.active_parent = self.old_parent;
            }
        });
    }
}

pub(crate) fn dispatch_annotation(
    op: usize,
    frame: &crate::syscall::SyscallFrame,
) -> Result<usize, raven_abi::errno::Errno> {
    use super::model::capture_abi;
    use raven_abi::{
        errno::Errno,
        types::{Handle, Rights},
    };
    let thread = crate::sched::current_thread().ok_or(Errno::ESRCH)?;
    if op == capture_abi::UNBIND {
        if frame.rdx | frame.r10 | frame.r8 | frame.r9 != 0 {
            return Err(Errno::EINVAL);
        }
        if frame.rsi == 0 {
            return Ok(0);
        }
        let _critical = crate::sync::critical();
        let mut trace = thread.dtrace.lock();
        if trace.cookie != frame.rsi {
            return Err(Errno::ESRCH);
        }
        trace.handler = Tag::default();
        trace.cookie = 0;
        trace.handle = 0;
        trace.block_op = 0;
        trace.block_phase = 0;
        return Ok(0);
    }
    if op == capture_abi::BIND && frame.rdx | frame.r10 | frame.r8 | frame.r9 != 0 {
        return Err(Errno::EINVAL);
    }
    let handle = Handle(u32::try_from(frame.rsi).map_err(|_| Errno::EBADF)?);
    let request = {
        let handles = thread.process.handles.lock();
        match handles.get(handle, Rights::WRITE) {
            Ok(crate::process::handle::Object::SchemeRequest(request)) => {
                alloc::sync::Arc::clone(request)
            }
            Ok(_) => return Err(Errno::EBADF),
            Err(Errno::EACCES) => return Err(Errno::EPERM),
            Err(e) => return Err(e),
        }
    };
    if !alloc::sync::Arc::ptr_eq(&thread.process, &request.server) {
        return Err(Errno::EPERM);
    }
    if request.done.load(Ordering::Acquire) || request.cancelled.load(Ordering::Acquire) {
        return Err(Errno::ESRCH);
    }
    let stamped = request.dtrace;
    let tag = Tag {
        generation: stamped.generation,
        root: stamped.record.root,
        id: request.id,
        kind: 2,
    };
    if !live(tag) {
        return Ok(0);
    }
    let _critical = crate::sync::critical();
    let mut trace = thread.dtrace.lock();
    if op == capture_abi::BIND {
        if live(trace.handler) {
            return Err(Errno::EBUSY);
        }
        let cookie = capture::node_id();
        if cookie == 0 {
            return Err(Errno::EAGAIN);
        }
        trace.handler = tag;
        trace.cookie = cookie;
        trace.handle = handle.0;
        trace.block_phase = 0;
        trace.block_op = 0;
        drop(trace);
        request_event(stamped, 5, thread.tid, 0, 0);
        return Ok(cookie as usize);
    }
    if op != capture_abi::BLOCK_MARK || frame.r9 != 0 {
        return Err(Errno::EINVAL);
    }
    if trace.handler.id != tag.id
        || trace.handler.generation != tag.generation
        || trace.handle != handle.0
        || stamped.record.peer_role != 3
        || stamped.record.op != 7
    {
        return Err(Errno::EPERM);
    }
    let phase = frame.rdx;
    let block_op = u32::try_from(frame.r10).map_err(|_| Errno::EINVAL)?;
    let status = i32::try_from(frame.r8).map_err(|_| Errno::EINVAL)?;
    if !matches!(block_op, 1..=3) || !(0..=4095).contains(&status) {
        return Err(Errno::EINVAL);
    }
    match phase {
        1 if trace.block_phase == 0 && status == 0 => {
            trace.block_phase = 1;
            trace.block_op = block_op;
        }
        2 if trace.block_phase == 1 && trace.block_op == block_op => trace.block_phase = 2,
        _ => return Err(Errno::EINVAL),
    }
    drop(trace);
    let mut record = stamped.record;
    record.kind = if phase == 1 { 18 } else { 19 };
    record.peer_tid = thread.tid;
    record.op = block_op;
    record.status = status;
    capture::emit(stamped.generation, record);
    Ok(0)
}

pub(crate) fn register(process: &crate::process::Process, name: &str, root: bool) {
    if !root {
        return;
    }
    let value = match name {
        "file" => 1,
        "ufs" => 2,
        "block" => 3,
        "disk" => 4,
        "initfs" => 5,
        _ => return,
    };
    let old = process.dtrace_role.load(Ordering::Acquire);
    process.dtrace_role.store(
        if old == 0 || old == value { value } else { 255 },
        Ordering::Release,
    );
    if capture::boot_mode() {
        capture::emit(
            capture::generation(),
            CaptureRecord {
                kind: 17,
                pid: process.id,
                role: value,
                ..CaptureRecord::EMPTY
            },
        );
    }
}

pub(crate) fn exiting(process: &crate::process::Process, code: i32) {
    if capture::enabled()
        && (capture::selected(process) || (capture::boot_mode() && role(process) != 0))
    {
        capture::emit(
            capture::generation(),
            CaptureRecord {
                kind: 15,
                pid: process.id,
                role: role(process),
                status: code,
                ..CaptureRecord::EMPTY
            },
        );
    }
    capture::process_exit(process.id);
}

pub(crate) fn exec_clear() {
    if !capture::enabled() {
        return;
    }
    crate::sched::with_current_thread(|thread| {
        *thread.dtrace.lock() = ThreadTrace::default();
    });
}

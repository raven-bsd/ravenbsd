// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Optional input notifications for keyboard, console and PTY endpoints.
//! Subscribe before the first read. The queue is authoritative: a signal
//! between an empty read and EVQ_WAIT stays pending until the client waits.

use alloc_crate::collections::BTreeMap;
use alloc_crate::collections::btree_map::Entry;
use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_scheme::{CallReply, HandlerResult};

use crate::event::{EventQueue, EvqEvent, SIGNALED, event_create, event_signal};
use crate::sync::Mutex;
use crate::sys::{call, handle_close, handle_dup, nanosleep};

pub use raven_proto_tty::INPUT_EVENT;

/// Server-side subscriptions. A user event is consumed by a wait, so each
/// independent open needs its own event. Repeated calls reuse that event.
pub struct InputEvents(Mutex<BTreeMap<u64, Handle>>);

impl InputEvents {
    /// Empty subscription set for a single scheme.
    pub const fn empty() -> Self {
        Self(Mutex::new(BTreeMap::new()))
    }

    /// Register a readable file. The dispatcher closes the staging duplicate
    /// after SEND; the provider keeps the signal capability until CLOSE.
    pub fn subscribe(
        &self,
        file: u64,
        readable: bool,
        capacity: usize,
    ) -> HandlerResult<CallReply> {
        if !readable {
            return Err(Errno::EACCES.into());
        }
        if capacity < 8 {
            return Err(Errno::E2BIG.into());
        }
        let mut events = self.0.lock();
        let event = match events.entry(file) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => *entry.insert(event_create()?),
        };
        let copy = handle_dup(event, Rights::READ.union(Rights::TRANSFER))?;
        let mut reply = CallReply::new(0);
        reply.attach(copy, Rights::READ.bits())?;
        Ok(reply)
    }

    /// Publish input, interrupt or EOF after updating the queue.
    pub fn notify(&self) {
        self.notify_where(|_| true);
    }

    /// Signal only the affected endpoints. The predicate runs under the subscription lock.
    pub fn notify_where(&self, affected: impl Fn(u64) -> bool) {
        for (&file, &event) in self.0.lock().iter() {
            if affected(file) {
                let _ = event_signal(event, 1);
            }
        }
    }

    /// Release the event when its file closes.
    pub fn remove(&self, file: u64) {
        if let Some(event) = self.0.lock().remove(&file) {
            let _ = handle_close(event);
        }
    }
}

/// Client-side wait for a single input file, with polling for legacy providers.
pub struct InputWait(Option<(EventQueue, Handle)>);

impl InputWait {
    /// Subscribe once, before reading any bytes.
    pub fn subscribe(file: Handle) -> Self {
        Self(Self::register(file).ok())
    }

    fn register(file: Handle) -> Result<(EventQueue, Handle), Errno> {
        let mut reply = [0; 8];
        call(file, INPUT_EVENT, &mut reply)?;
        let [a, b, c, d, e, f, g, h] = reply;
        if u32::from_le_bytes([e, f, g, h]) != Rights::READ.bits() {
            return Err(Errno::EPROTO);
        }
        let event = Handle(u32::from_le_bytes([a, b, c, d]));
        let queue = EventQueue::create().inspect_err(|_| {
            let _ = handle_close(event);
        })?;
        queue.add(event, SIGNALED, 1).inspect_err(|_| {
            let _ = handle_close(queue.handle());
            let _ = handle_close(event);
        })?;
        Ok((queue, event))
    }

    /// Retry after a wake or a bounded check for provider death or session stop.
    pub fn wait(&self) {
        if let Some((queue, _)) = self.0
            && queue.wait(&mut [EvqEvent::default()], 500_000_000).is_ok()
        {
            return;
        }
        let _ = nanosleep(10_000_000);
    }
}

impl Drop for InputWait {
    fn drop(&mut self) {
        if let Some((queue, event)) = self.0 {
            let _ = handle_close(queue.handle());
            let _ = handle_close(event);
        }
    }
}

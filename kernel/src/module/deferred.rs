// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use crate::sched::{self, wait::WaitQueue};

/// Recheck the state under the wait queue lock. The waker updates state and
/// releases its state lock before waking this queue.
pub(super) fn wait(
    queue: &WaitQueue,
    key: u64,
    deadline: Option<u64>,
    sleeping: impl FnOnce() -> bool,
) {
    let id = sched::current_thread().expect("module worker thread").id;
    let token = sched::begin_block().expect("module worker wait token");
    if queue.enqueue_if(0, key, || Ok(sleeping())) == Ok(true) {
        if let Some(deadline) = deadline {
            sched::add_sleep(token, deadline, 0);
        }
        let _ = sched::block_current();
        queue.remove(0, key, id);
    }
    sched::end_block(token);
}

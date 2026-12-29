// SPDX-License-Identifier: BSD-3-Clause
//! BCM2711 mailbox FIFO shared by the display monitor and platform server.

/// Mailbox 1 status controls ARM writes. Mailbox 0 status controls reads.
pub const WRITE_STATUS: usize = 0x38;

/// Only pop a reply matching the caller's DMA address AND channel. Each
/// producer has one exclusive DMA buffer and one outstanding transaction.
/// A different owner can safely drain its own reply while we wait.
pub fn receive(word: u32, polls: usize, read: impl FnMut(usize) -> Option<u32>) -> bool {
    receive_with_wait(word, polls, read, core::hint::spin_loop)
}

/// Check immediately, then wait between attempts. A sleeping caller must
/// retain its outstanding DMA buffer but hold no lock needed by other owners.
pub fn receive_with_wait(
    word: u32,
    polls: usize,
    mut read: impl FnMut(usize) -> Option<u32>,
    mut wait: impl FnMut(),
) -> bool {
    const STATUS: usize = 0x18;
    const EMPTY: u32 = 1 << 30;
    const PEEK: usize = 0x10;
    const READ: usize = 0;
    for attempt in 0..polls {
        if attempt != 0 {
            wait();
        }
        let Some(status) = read(STATUS) else {
            return false;
        };
        if status & EMPTY == 0 && read(PEEK) == Some(word) {
            return read(READ) == Some(word);
        }
    }
    false
}

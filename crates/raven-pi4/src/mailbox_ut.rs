// SPDX-License-Identifier: BSD-3-Clause
use crate::mailbox::receive;

#[test]
fn display_and_platform_replies_share_channel_without_stealing() {
    let display = 0xc001_0008;
    let platform = 0xc002_0008;
    let mut fifo = std::collections::VecDeque::from([platform, display]);
    let mut read = |reg| match reg {
        0x18 => Some(if fifo.is_empty() { 1 << 30 } else { 0 }),
        0x10 => fifo.front().copied(),
        0 => fifo.pop_front(),
        _ => panic!("unexpected register"),
    };
    assert!(!receive(display, 3, &mut read));
    assert!(receive(platform, 1, &mut read));
    assert!(receive(display, 1, &mut read));
    assert!(!receive(display, 1, &mut read));
}

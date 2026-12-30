// SPDX-License-Identifier: BSD-3-Clause
//! Private packet boundary. One owner per controller epoch. A UART adds
//! incremental H4 framing; a USB adapter can deliver typed packets directly.
//! No raw controller endpoint is published to arbitrary processes.
use alloc::{vec, vec::Vec};
use raven_pi4::bluetooth::Error;

/// Largest ACL header and payload including the H4 indicator.
pub const MAX_FRAME: usize = 5 + u16::MAX as usize;

/// Link diagnostics. Bytes include the H4 packet indicator.
#[derive(Default, Debug, Clone, Copy)]
pub struct Counters {
    /// Bytes accepted by the transport.
    pub tx: u64,
    /// Bytes in valid received packets.
    pub rx: u64,
    /// Fully transmitted packets.
    pub sent: u64,
    /// Received packets.
    pub received: u64,
    /// Submissions refused due to queue capacity.
    pub stalled: u64,
    /// Maximum number of pending packets.
    pub high: usize,
    /// ACL completions reported by the controller.
    pub completed: u64,
    /// Queued packets discarded on retirement.
    pub cancelled: u64,
}

/// Fixed pool. Queue depth is a memory budget, independent of the wire MTU.
struct Queue {
    slots: Vec<Vec<u8>>,
    head: usize,
    len: usize,
}
impl Queue {
    fn new(depth: usize, size: usize) -> Self {
        Self {
            slots: (0..depth).map(|_| Vec::with_capacity(size)).collect(),
            head: 0,
            len: 0,
        }
    }
    fn push(&mut self, packet: &[u8]) -> bool {
        if self.len == self.slots.len() {
            return false;
        }
        let index = (self.head + self.len) % self.slots.len();
        self.slots[index].extend_from_slice(packet);
        self.len += 1;
        true
    }
    fn pop(&mut self) {
        self.slots[self.head].fill(0);
        self.slots[self.head].clear();
        self.head = (self.head + 1) % self.slots.len();
        self.len -= 1;
    }
}

/// Command and ACL credits are independent. Never interleave a partially
/// transmitted frame with a new command. Drop this object on recovery.
pub struct Link {
    queues: [Queue; 2],
    active: Option<usize>,
    offset: usize,
    mtu: usize,
    commands: u8,
    available: u16,
    outstanding: Vec<u16>,
    retired: bool,
    /// Totals since the last controller initialization.
    pub stats: Counters,
}
impl Link {
    /// Use the controller's Read Buffer Size response for its shared ACL pool.
    pub fn new(mtu: u16, count: u16) -> Result<Self, Error> {
        if mtu == 0 || count == 0 {
            return Err(Error::Completion);
        }
        Ok(Self {
            queues: [
                Queue::new(4, 259),
                Queue::new(usize::from(count.min(8)), usize::from(mtu) + 5),
            ],
            active: None,
            offset: 0,
            mtu: mtu.into(),
            commands: 1,
            available: count,
            outstanding: vec![0; 0xf00],
            retired: false,
            stats: Counters::default(),
        })
    }
    /// Admission for a direct command outside the standalone scheduler.
    /// Only the worker may transfer this allowance, after its last RX pump.
    pub fn command_allowance(&self) -> Option<core::num::NonZeroU8> {
        if self.retired || self.active.is_some() || self.queues.iter().any(|q| q.len != 0) {
            return None;
        }
        core::num::NonZeroU8::new(self.commands)
    }

    /// False means retry later. Invalid frames never reserve credits.
    pub fn submit(&mut self, packet: &[u8]) -> Result<bool, Error> {
        if self.retired {
            return Err(Error::Transport);
        }
        let i = match packet {
            [1, _, _, n, p @ ..] if usize::from(*n) == p.len() => 0,
            [2, _, h, a, b, p @ ..]
                if h & 15 != 15
                    && p.len() == usize::from(u16::from_le_bytes([*a, *b]))
                    && p.len() <= self.mtu =>
            {
                1
            }
            _ => return Err(Error::Completion),
        };
        let queued = self.queues[i].push(packet);
        self.stats.high = self.stats.high.max(self.queues[0].len + self.queues[1].len);
        self.stats.stalled += u64::from(!queued);
        Ok(queued)
    }
    /// Try one write. The adapter returns the number of bytes accepted.
    pub fn transmit(
        &mut self,
        send: impl FnOnce(&[u8]) -> Result<usize, Error>,
    ) -> Result<bool, Error> {
        if self.retired {
            return Err(Error::Transport);
        }
        let i = if let Some(i) = self.active {
            i
        } else if self.commands > 0 && self.queues[0].len > 0 {
            self.commands -= 1;
            0
        } else if self.available > 0 && self.queues[1].len > 0 {
            self.available -= 1;
            1
        } else {
            return Ok(false);
        };
        self.active = Some(i);
        let q = &mut self.queues[i];
        let frame = &q.slots[q.head];
        let remaining = &frame[self.offset..];
        let n = send(remaining)?;
        if n > remaining.len() {
            return Err(Error::Transport);
        }
        self.stats.tx += n as u64;
        self.offset += n;
        if self.offset == frame.len() {
            if i == 1 {
                self.outstanding[usize::from(u16::from_le_bytes([frame[1], frame[2]]) & 0xfff)] +=
                    1;
            }
            self.stats.sent += 1;
            self.active = None;
            self.offset = 0;
            q.pop();
        }
        Ok(n != 0)
    }
    /// Deliver synchronously from the receive buffer. The consumer must
    /// consume or explicitly refuse each packet before RX is rearmed.
    pub fn receive(
        &mut self,
        p: &[u8],
        deliver: impl FnOnce(&[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.retired {
            return Err(Error::Transport);
        }
        match p {
            [4, kind, n, data @ ..] if usize::from(*n) == data.len() => match (*kind, data) {
                (14, [credits, _, _, ..]) | (15, [_, credits, _, _]) => self.commands = *credits,
                (19, [n, items @ ..]) if items.len() == usize::from(*n) * 4 => {
                    for &[a, b, c, d] in items.as_chunks::<4>().0 {
                        let count = u16::from_le_bytes([c, d]);
                        let tracked = self
                            .outstanding
                            .get_mut(usize::from(u16::from_le_bytes([a, b])))
                            .ok_or(Error::Completion)?;
                        *tracked = tracked.checked_sub(count).ok_or(Error::Completion)?;
                        self.available =
                            self.available.checked_add(count).ok_or(Error::Completion)?;
                        self.stats.completed += u64::from(count);
                    }
                }
                (5, [0, a, b, _]) => {
                    let tracked = self
                        .outstanding
                        .get_mut(usize::from(u16::from_le_bytes([*a, *b])))
                        .ok_or(Error::Completion)?;
                    self.available += *tracked;
                    *tracked = 0;
                }
                (14 | 15 | 19, _) => return Err(Error::Completion),
                _ => {}
            },
            [2, _, _, a, b, data @ ..]
                if usize::from(u16::from_le_bytes([*a, *b])) == data.len() => {}
            _ => return Err(Error::Completion),
        }
        self.stats.rx += p.len() as u64;
        self.stats.received += 1;
        // Opcode zero only updates Num_HCI_Command_Packets. It cannot
        // complete a pending standalone command or replace its reply.
        match p {
            [4, 14, _, _, 0, 0, ..] | [4, 15, 4, _, _, 0, 0] => Ok(()),
            _ => deliver(p),
        }
    }
    /// Retire the epoch. A partly sent frame requires a transport reset.
    pub fn cancel(&mut self) {
        self.retired = true;
        for q in &mut self.queues {
            while q.len != 0 {
                q.pop();
                self.stats.cancelled += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backpressure_and_independent_credits() {
        let mut h = Link::new(300, 1).unwrap();
        let mut acl = vec![0; 305];
        acl[..5].copy_from_slice(&[2, 1, 0, 44, 1]);
        assert!(h.submit(&acl).unwrap());
        assert!(!h.submit(&acl).unwrap());
        h.transmit(|_| Ok(8)).unwrap();
        let cmd = [1, 3, 12, 0];
        h.submit(&cmd).unwrap();
        h.transmit(|v| {
            assert_eq!(v.len(), 297);
            Ok(v.len())
        })
        .unwrap();
        h.submit(&acl).unwrap();
        h.transmit(|v| {
            assert_eq!(v, cmd);
            Ok(v.len())
        })
        .unwrap();
        h.submit(&cmd).unwrap();
        assert!(!h.transmit(|_| panic!()).unwrap());
        h.receive(&[4, 19, 5, 1, 1, 0, 1, 0], |_| Ok(())).unwrap();
        h.transmit(|v| {
            assert_eq!(v, acl);
            Ok(v.len())
        })
        .unwrap();
        h.receive(&[4, 14, 4, 1, 3, 12, 0], |_| Ok(())).unwrap();
        assert!(h.transmit(|v| Ok(v.len())).unwrap());
        assert!(h.receive(&[4, 19, 5, 1, 1, 0, 2, 0], |_| Ok(())).is_err());
        h.cancel();
        assert!(h.submit(&cmd).is_err());
    }
    #[test]
    fn max_acl_and_command_and_concatenated_h4() {
        let mut link = Link::new(u16::MAX, 1).unwrap();
        let mut frame = vec![0; MAX_FRAME];
        frame[..5].copy_from_slice(&[2, 1, 0, 255, 255]);
        assert!(link.submit(&frame).unwrap());
        let mut cmd = vec![0; 259];
        cmd[..4].copy_from_slice(&[1, 2, 3, 255]);
        assert!(link.submit(&cmd).unwrap());
        frame.extend([4, 14, 4, 1, 3, 12, 0]);
        let mut h = raven_pi4::radio::H4::<MAX_FRAME>::default();
        for chunk in frame.chunks(7) {
            for &b in chunk {
                if let Some(p) = h.push(b).unwrap() {
                    link.receive(p, |_| Ok(())).unwrap();
                }
            }
        }
        assert_eq!(link.stats.received, 2);
    }
}

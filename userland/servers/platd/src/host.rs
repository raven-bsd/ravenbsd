// SPDX-License-Identifier: BSD-3-Clause
//! External host packet queues. The host owns HCI credits. Only transport
//! capacity and framing are enforced here; see docs/bt-hci.md.
use crate::control::{HOST, IDLE, OFFLINE};
use alloc::{collections::VecDeque, vec::Vec};
use core::sync::atomic::{AtomicU32, Ordering};
use pi4_radio::hci::{Link, MAX_FRAME};
use raven_abi::errno::Errno;
use raven_pi4::{
    bluetooth::{AuxInterrupt, AuxRx, Error},
    radio::H4,
};

/// Called under the channel lock. Exclude new opens before dropping the
/// old file and keep them excluded through firmware and ROM verification.
pub(super) fn retire<T>(state: &AtomicU32, slot: &mut Option<T>) -> Option<T> {
    state.store(crate::control::STARTING, Ordering::Release);
    slot.take()
}

pub(super) fn admission<const N: usize>(
    link: &pi4_radio::hci::Link,
    h4: &raven_pi4::radio::H4<N>,
) -> Option<core::num::NonZeroU8> {
    link.command_allowance().filter(|_| h4.at_boundary())
}

/// Standalone RX owns the FIFO until commit observes it empty. Never wait
/// for an interrupt merely to discover input that is already buffered.
pub(super) fn wait_admission<const N: usize, F: FnMut(usize, Option<u32>) -> Result<u32, Error>>(
    uart: &mut AuxRx<F>,
    irq: &mut impl AuxInterrupt,
    h4: &mut H4<N>,
    link: &mut Link,
    mut now: impl FnMut() -> Result<u64, Error>,
    mut closed: impl FnMut() -> bool,
    devices: &mut pi4_radio::discovery::Devices,
    mut commit: impl FnMut(&mut AuxRx<F>, &mut Link, core::num::NonZeroU8) -> Result<bool, Error>,
) -> Result<bool, Error> {
    let deadline = now()?.saturating_add(2000);
    let mut fifo = [0; 128];
    let mut delivered = false;
    loop {
        if closed() {
            return Ok(false);
        }
        let n = uart.drain_fifo(&mut fifo)?;
        if delivered {
            irq.ack()?;
            delivered = false;
        }
        for &byte in &fifo[..n] {
            if let Some(packet) = h4.push(byte).map_err(|_| Error::Completion)? {
                link.receive(packet, |p| match p {
                    [4, 16, ..] => Err(Error::Completion),
                    [4, ..] => devices.event(p),
                    _ => Ok(()),
                })?;
            }
        }
        let left = deadline.saturating_sub(now()?);
        if left == 0 {
            return Err(Error::Timeout);
        }
        if n == fifo.len() {
            continue;
        }
        if let Some(grant) = admission(link, h4) {
            if commit(uart, link, grant)? {
                return Ok(true);
            }
            // More input arrived between decoding and the final LSR read.
            continue;
        }
        match irq.wait(left.min(100) as u32) {
            Ok(()) => delivered = true,
            Err(Error::Timeout) => (),
            Err(e) => return Err(e),
        }
    }
}

struct Packets {
    slots: VecDeque<Vec<u8>>,
    len: usize,
}

impl Packets {
    fn new(count: usize, capacity: usize) -> Result<Self, Errno> {
        let mut slots = VecDeque::new();
        slots.try_reserve_exact(count).map_err(|_| Errno::ENOMEM)?;
        for _ in 0..count {
            let mut slot = Vec::new();
            slot.try_reserve_exact(capacity)
                .map_err(|_| Errno::ENOMEM)?;
            slots.push_back(slot);
        }
        Ok(Self { slots, len: 0 })
    }
    fn push(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        let slot = self.slots.get_mut(self.len).ok_or(Errno::EAGAIN)?;
        if bytes.len() > slot.capacity() {
            return Err(Errno::EMSGSIZE);
        }
        slot.extend_from_slice(bytes);
        self.len += 1;
        Ok(())
    }
    fn pop(&mut self) {
        self.slots[0].fill(0);
        self.slots[0].clear();
        self.slots.rotate_left(1);
        self.len -= 1;
    }
}
impl Drop for Packets {
    fn drop(&mut self) {
        for slot in &mut self.slots {
            slot.fill(0)
        }
    }
}

pub(super) struct Lease {
    pub file: u64,
    pub closed: bool,
    tx: Packets,
    rx: Packets,
    mtu: usize,
    admitted: bool,
    reset_required: bool,
    offset: usize,
}
impl Lease {
    pub fn claim(state: &AtomicU32, file: u64, mtu: u16) -> Result<Self, Errno> {
        match state.load(Ordering::Acquire) {
            IDLE => {}
            OFFLINE => return Err(Errno::ENODEV),
            _ => return Err(Errno::EBUSY),
        }
        // Do not publish ownership until the entire pool is available.
        let mtu = usize::from(mtu);
        let tx = Packets::new(8, (mtu + 5).max(259))?;
        let rx = Packets::new(16, MAX_FRAME)?;
        state
            .compare_exchange(IDLE, HOST, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|s| {
                if s == OFFLINE {
                    Errno::ENODEV
                } else {
                    Errno::EBUSY
                }
            })?;
        Ok(Self {
            file,
            closed: false,
            tx,
            rx,
            mtu,
            admitted: false,
            reset_required: true,
            offset: 0,
        })
    }
    // Open reserves exclusivity, but can race the last standalone IRQ.
    // A positive grant authorizes the initial Reset only; subsequent
    // accounting belongs entirely to the host.
    pub fn try_admit<F: FnMut(usize, Option<u32>) -> Result<u32, Error>>(
        &mut self,
        uart: &mut AuxRx<F>,
        link: &mut Link,
        grant: core::num::NonZeroU8,
    ) -> Result<bool, Error> {
        // Under the channel lock this empty LSR sample is the handoff point.
        if self.closed || uart.rx_pending()? {
            return Ok(false);
        }
        link.cancel();
        self.admit(grant);
        Ok(true)
    }
    fn admit(&mut self, _grant: core::num::NonZeroU8) {
        self.admitted = true;
    }
    pub fn check(&self, file: u64) -> Result<(), Errno> {
        if self.closed || self.file != file {
            Err(Errno::EPIPE)
        } else {
            Ok(())
        }
    }
    pub fn write(&mut self, file: u64, p: &[u8]) -> Result<usize, Errno> {
        self.check(file)?;
        match p {
            [1, _, hi, n, data @ ..] if data.len() == usize::from(*n) => {
                if hi & 0xfc == 0xfc {
                    return Err(Errno::EOPNOTSUPP);
                }
            }
            [2, _, hi, a, b, data @ ..]
                if hi & 15 != 15 && data.len() == usize::from(u16::from_le_bytes([*a, *b])) =>
            {
                if data.len() > self.mtu {
                    return Err(Errno::EMSGSIZE);
                }
            }
            [1 | 2, ..] | [] => return Err(Errno::EINVAL),
            _ => return Err(Errno::EOPNOTSUPP),
        }
        if self.reset_required && p != [1, 3, 12, 0] {
            return Err(Errno::EPROTO);
        }
        if !self.admitted {
            return Err(Errno::EAGAIN);
        }
        self.tx.push(p)?;
        self.reset_required = false;
        Ok(p.len())
    }
    pub fn read(&mut self, file: u64, out: &mut [u8]) -> Result<usize, Errno> {
        self.check(file)?;
        if self.rx.len == 0 {
            return Err(Errno::EAGAIN);
        }
        let p = &self.rx.slots[0];
        let n = p.len();
        out.get_mut(..n).ok_or(Errno::EMSGSIZE)?.copy_from_slice(p);
        self.rx.pop();
        Ok(n)
    }
    // Called only for a complete packet from the incremental H4 decoder.
    pub fn receive(&mut self, p: &[u8]) -> Result<bool, Errno> {
        if !matches!(p, [2 | 4, ..]) {
            return Err(Errno::EOPNOTSUPP);
        }
        let notify = self.rx.len == 0;
        self.rx.push(p)?;
        Ok(notify)
    }
    pub fn pending(&self) -> bool {
        self.tx.len > 0
    }
    // A partial frame stays at the head. Notify only when a previously
    // full queue becomes writable.
    pub fn transmit<E>(&mut self, send: impl FnOnce(&[u8]) -> Result<usize, E>) -> Result<bool, E> {
        if !self.pending() {
            return Ok(false);
        }
        let p = &self.tx.slots[0];
        self.offset += send(&p[self.offset..])?;
        if self.offset != p.len() {
            return Ok(false);
        }
        let notify = self.tx.len == self.tx.slots.len();
        self.tx.pop();
        self.offset = 0;
        Ok(notify)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn claim_racing_last_pump_waits_for_real_credit() {
        use pi4_radio::hci::Link;
        let state = AtomicU32::new(IDLE);
        let reset = [1, 3, 12, 0];
        for update in [[4, 15, 4, 0, 2, 0, 0].as_slice(), &[4, 14, 3, 2, 0, 0]] {
            let mut link = Link::new(1021, 8).unwrap();
            let mut reply = None;
            link.receive(&[4, 14, 4, 0, 0x45, 12, 0], |p| {
                reply = Some(p.to_vec());
                Ok(())
            })
            .unwrap();
            let mut h4 = raven_pi4::radio::H4::<258>::default();
            assert!(admission(&link, &h4).is_none());
            // Idle credit can change in either direction during a claim.
            if update[1] == 15 {
                link.receive(update, |_| panic!("credit-only reply"))
                    .unwrap();
                h4.push(4).unwrap();
                assert!(admission(&link, &h4).is_none());
            }
            let mut lease = std::thread::scope(|s| {
                let claim = s.spawn(|| Lease::claim(&state, 17, 1021).unwrap());
                if update[1] == 15 {
                    for byte in [15, 4, 0, 0, 0, 0] {
                        if let Some(p) = h4.push(byte).unwrap() {
                            link.receive(p, |_| panic!("credit-only reply")).unwrap();
                        }
                    }
                }
                claim.join().unwrap()
            });
            assert!(matches!(Lease::claim(&state, 18, 1021), Err(Errno::EBUSY)));
            assert!(admission(&link, &h4).is_none());
            assert_eq!(lease.write(17, &reset), Err(Errno::EAGAIN));
            assert_eq!(lease.write(17, &[1, 1, 16, 0]), Err(Errno::EPROTO));
            lease.transmit::<()>(|_| panic!("early TX")).unwrap();
            link.receive(update, |_| panic!("overwrote completion"))
                .unwrap();
            assert_eq!(reply.unwrap(), [4, 14, 4, 0, 0x45, 12, 0]);
            let grant = admission(&link, &h4).unwrap();
            assert_eq!(grant.get(), 2);
            link.cancel();
            lease.admit(grant);
            assert_eq!(lease.write(17, &reset), Ok(4));
            lease
                .transmit::<()>(|p| {
                    assert_eq!(p, reset);
                    Ok(p.len())
                })
                .unwrap();
            assert!(!lease.pending());
            state.store(IDLE, Ordering::Release);
        }
    }
    #[test]
    fn exclusive_handoff_and_restart() {
        let state = AtomicU32::new(IDLE);
        let mut h = Lease::claim(&state, 17, 1021).unwrap();
        assert!(matches!(Lease::claim(&state, 18, 1021), Err(Errno::EBUSY)));
        assert_eq!(h.write(17, &[1, 1, 16, 0]), Err(Errno::EPROTO));
        assert_eq!(h.write(17, &[1, 24, 252, 0]), Err(Errno::EOPNOTSUPP));
        h.admit(core::num::NonZeroU8::MIN);
        h.write(17, &[1, 3, 12, 0]).unwrap();
        h.receive(&[4, 14, 4, 1, 3, 12, 0]).unwrap();
        h.closed = true;
        assert_eq!(h.read(17, &mut [0; 7]), Err(Errno::EPIPE));
        assert!(Lease::claim(&state, 18, 1021).is_err());
        drop(h);
        state.store(IDLE, Ordering::Release);
        let mut h = Lease::claim(&state, 18, 1021).unwrap();
        assert_eq!(h.read(17, &mut [0; 7]), Err(Errno::EPIPE));
        assert_eq!(h.read(18, &mut [0; 7]), Err(Errno::EAGAIN));
        assert!(!h.pending());
    }
    #[test]
    fn packets_survive_short_reads_partial_writes_and_pressure() {
        let mut h = Lease::claim(&AtomicU32::new(IDLE), 1, 1021).unwrap();
        h.admit(core::num::NonZeroU8::MIN);
        let reset = [1, 3, 12, 0];
        h.write(1, &reset).unwrap();
        let mut acl = alloc::vec![0;1026];
        acl[..5].copy_from_slice(&[2, 1, 32, 253, 3]);
        assert_eq!(h.write(1, &acl[..1025]), Err(Errno::EINVAL));
        for _ in 0..7 {
            h.write(1, &acl).unwrap();
        }
        assert_eq!(h.write(1, &acl), Err(Errno::EAGAIN));
        let mut sent = Vec::new();
        while h.pending() {
            h.transmit(|p| {
                let n = p.len().min(7);
                sent.extend_from_slice(&p[..n]);
                Ok::<_, ()>(n)
            })
            .unwrap();
        }
        assert_eq!(&sent[..4], &reset);
        assert_eq!(&sent[4..], acl.repeat(7));
        let event = [4, 19, 5, 1, 1, 0, 1, 0];
        for _ in 0..8 {
            h.receive(&event).unwrap();
            h.receive(&acl).unwrap();
        }
        assert_eq!(h.receive(&event), Err(Errno::EAGAIN));
        assert_eq!(h.read(1, &mut [0; 2]), Err(Errno::EMSGSIZE));
        let mut out = [0; 1026];
        for _ in 0..8 {
            assert_eq!(h.read(1, &mut out), Ok(event.len()));
            assert_eq!(&out[..event.len()], &event);
            assert_eq!(h.read(1, &mut out), Ok(acl.len()));
            assert_eq!(&out[..], acl);
        }
    }
}

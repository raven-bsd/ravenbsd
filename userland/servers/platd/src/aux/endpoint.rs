// SPDX-License-Identifier: BSD-3-Clause
//! Packet endpoint shared by the sole platform dispatcher and AUX worker.
use super::{AuxInterrupt, Error, LevelIrq, now};
use crate::{control::JOB, host::Lease};
use core::sync::atomic::{AtomicU16, Ordering};
use pi4_radio::hci::MAX_FRAME;
use raven_abi::{errno::Errno, types::Handle};
use raven_pi4::{bluetooth::AuxRx, radio::H4};
use raven_rt::{
    event::{EventQueue, EvqEvent, SIGNALED, event_create, event_signal},
    handle_close,
    input::InputEvents,
    sync::Mutex,
};
use raven_scheme::{CallReply, HandlerResult};

struct Channel {
    lease: Lease,
    wake: Handle,
}
impl Drop for Channel {
    fn drop(&mut self) {
        let _ = handle_close(self.wake);
    }
}
static CHANNEL: Mutex<Option<Channel>> = Mutex::new(None);
static NOTIFY: InputEvents = InputEvents::empty();
pub(super) static MTU: AtomicU16 = AtomicU16::new(0);

/// Atomically reserve the diagnostic scheduler and an exclusive file epoch.
pub fn open(file: u64) -> Result<(), Errno> {
    let mut slot = CHANNEL.lock();
    if slot.is_some() {
        return Err(Errno::EBUSY);
    }
    let wake = event_create()?;
    let lease = Lease::claim(&JOB, file, MTU.load(Ordering::Acquire)).inspect_err(|_| {
        let _ = handle_close(wake);
    })?;
    *slot = Some(Channel { lease, wake });
    Ok(())
}
/// Last close wakes the worker even if no controller IRQ is pending.
pub fn close(file: u64) {
    if let Some(ch) = CHANNEL.lock().as_mut()
        && ch.lease.file == file
    {
        ch.lease.closed = true;
        let _ = event_signal(ch.wake, 1);
    }
    NOTIFY.remove(file);
}
/// Subscribe once, then drain packets until EAGAIN.
pub fn subscribe(file: u64, cap: usize) -> HandlerResult<CallReply> {
    let slot = CHANNEL.lock();
    slot.as_ref().ok_or(Errno::EPIPE)?.lease.check(file)?;
    NOTIFY.subscribe(file, true, cap)
}
/// Consume one packet, preserving it on a short buffer.
pub fn read(file: u64, out: &mut [u8]) -> Result<usize, Errno> {
    CHANNEL
        .lock()
        .as_mut()
        .ok_or(Errno::EPIPE)?
        .lease
        .read(file, out)
}
/// Accept one packet without waiting for IRQ or controller completion.
pub fn write(file: u64, p: &[u8]) -> Result<usize, Errno> {
    let mut slot = CHANNEL.lock();
    let ch = slot.as_mut().ok_or(Errno::EPIPE)?;
    let wake = !ch.lease.pending();
    let n = ch.lease.write(file, p)?;
    if wake && event_signal(ch.wake, 1).is_err() {
        ch.lease.closed = true;
        return Err(Errno::EPIPE);
    }
    Ok(n)
}

fn closed() -> bool {
    CHANNEL.lock().as_ref().is_none_or(|ch| ch.lease.closed)
}

pub(super) fn retire() {
    let mut slot = CHANNEL.lock();
    let old = crate::host::retire(&JOB, &mut *slot);
    drop(slot);
    if let Some(ch) = old {
        NOTIFY.notify();
        NOTIFY.remove(ch.lease.file);
    }
}

// Keep IRQ and TX notifications in the same wait set. No dispatch lock
// spans a wait, and only the AUX worker ever touches the registers.
pub(super) fn serve<F: FnMut(usize, Option<u32>) -> Result<u32, Error>>(
    uart: &mut AuxRx<F>,
    irq: &mut LevelIrq,
    h4: &mut H4<MAX_FRAME>,
    link: &mut pi4_radio::hci::Link,
    devices: &mut pi4_radio::discovery::Devices,
) -> Result<(), Error> {
    let wake = CHANNEL.lock().as_ref().ok_or(Error::Transport)?.wake;
    let queue = EventQueue::create().map_err(|_| Error::Transport)?;
    let result = (|| {
        queue
            .add(irq.0.handle(), SIGNALED, 1)
            .map_err(|_| Error::Transport)?;
        queue.add(wake, SIGNALED, 2).map_err(|_| Error::Transport)?;
        if !crate::host::wait_admission(
            uart,
            irq,
            h4,
            link,
            now,
            closed,
            devices,
            |uart, link, grant| {
                let mut slot = CHANNEL.lock();
                let lease = &mut slot.as_mut().ok_or(Error::Transport)?.lease;
                lease.try_admit(uart, link, grant)
            },
        )? {
            return Ok(());
        }
        NOTIFY.notify();
        raven_rt::console_println!("platd: BT external HCI owner acquired");
        let mut stalled = None;
        let mut fifo = [0; 128];
        let mut events = [EvqEvent::default(); 2];
        loop {
            let mut slot = CHANNEL.lock();
            let lease = &mut slot.as_mut().ok_or(Error::Transport)?.lease;
            if lease.closed {
                return Ok(());
            }
            let mut finished = false;
            let notify = lease.transmit(|p| {
                let n = uart.send_fragment(p)?;
                finished = n == p.len();
                if n > 0 {
                    stalled = None
                }
                Ok::<_, Error>(n)
            })?;
            let pending = lease.pending();
            drop(slot);
            if notify {
                NOTIFY.notify()
            }
            if finished && pending {
                continue;
            }
            if pending {
                let t = now()?;
                if t.saturating_sub(*stalled.get_or_insert(t)) >= 2000 {
                    return Err(Error::Timeout);
                }
            } else {
                stalled = None
            }
            let count = queue
                .wait(
                    &mut events,
                    if pending { 100_000_000 } else { 1_000_000_000 },
                )
                .map_err(|_| Error::Transport)?;
            if !events[..count].iter().any(|e| e.cookie == 1) {
                continue;
            }
            match irq.wait(1) {
                Err(Error::Timeout) => continue,
                r => r?,
            }
            let n = uart.drain(&mut fifo)?;
            irq.ack()?;
            for &b in &fifo[..n] {
                if let Some(packet) = h4.push(b).map_err(|_| Error::Completion)? {
                    let mut slot = CHANNEL.lock();
                    let lease = &mut slot.as_mut().ok_or(Error::Transport)?.lease;
                    if lease.closed {
                        return Ok(());
                    }
                    let notify = lease.receive(packet).map_err(|_| Error::Transport)?;
                    let fatal = matches!(packet, [4, 16, ..]);
                    drop(slot);
                    if notify {
                        NOTIFY.notify()
                    }
                    if fatal {
                        return Err(Error::Completion);
                    }
                }
            }
        }
    })();
    let _ = handle_close(queue.handle());
    result
}

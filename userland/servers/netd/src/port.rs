// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Keep the stack and its sockets while a frame service is restarted.
use alloc::rc::Rc;
use core::cell::RefCell;
use raven_netcore::{Device, DeviceCaps, Instant, TxError};

pub(crate) struct Port<D> {
    caps: DeviceCaps,
    pub(crate) ring: Rc<RefCell<Option<D>>>,
}

impl<D> Clone for Port<D> {
    fn clone(&self) -> Self {
        Self {
            caps: self.caps,
            ring: self.ring.clone(),
        }
    }
}

impl<D: Device> Port<D> {
    pub fn new(device: D) -> Self {
        Self {
            caps: device.capabilities(),
            ring: Rc::new(RefCell::new(Some(device))),
        }
    }
    pub fn disconnect(&mut self) {
        self.ring.borrow_mut().take();
    }
    pub fn replace(&mut self, device: D) -> bool {
        let mut slot = self.ring.borrow_mut();
        if slot.is_some() || self.caps != device.capabilities() {
            return false;
        }
        *slot = Some(device);
        true
    }
}
impl<D: Device> Device for Port<D> {
    fn capabilities(&self) -> DeviceCaps {
        self.caps
    }
    fn receive(&mut self, now: Instant, consume: &mut dyn FnMut(&[u8])) -> bool {
        self.ring
            .borrow_mut()
            .as_mut()
            .is_some_and(|d| d.receive(now, consume))
    }
    fn transmit(
        &mut self,
        now: Instant,
        len: usize,
        fill: &mut dyn FnMut(&mut [u8]),
    ) -> Result<(), TxError> {
        self.ring
            .borrow_mut()
            .as_mut()
            .ok_or(TxError::Down)?
            .transmit(now, len, fill)
    }
    fn tx_idle(&mut self) -> bool {
        self.ring.borrow_mut().as_mut().is_none_or(Device::tx_idle)
    }
}

/// A lost TX wake never invalidates an already published descriptor.
#[derive(Default)]
pub(crate) struct Doorbell {
    due: Option<i64>,
    interval: i64,
}

impl Doorbell {
    pub fn published(&mut self, now: i64, signalled: bool) {
        if signalled {
            self.due = None;
        } else if self.due.is_none() {
            self.interval = 1;
            self.due = Some(now.saturating_add(1));
        }
    }
    pub fn delay(&self, now: i64) -> Option<u64> {
        self.due.map(|t| t.saturating_sub(now).max(0) as u64)
    }
    pub fn service(&mut self, now: i64, busy: bool, signal: impl FnOnce() -> bool) {
        if !busy {
            self.due = None;
        }
        if self.delay(now) != Some(0) {
            return;
        }
        if signal() {
            self.due = None;
        } else {
            self.interval = (self.interval * 2).min(64);
            self.due = Some(now.saturating_add(self.interval));
        }
    }
}

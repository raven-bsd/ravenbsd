// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! One Classic HID pair in Basic Mode. Wire fields and channel order follow
//! NetBSD sys/netbt/l2cap{.h,_signal.c} and sys/dev/bluetooth/bthidev.c.
//! Complete single-command SDUs only; no allocation or continuation state.
use raven_pi4::bluetooth::Error;

const CONTROL: u16 = 0x11;
const INTERRUPT: u16 = 0x13;
const DYNAMIC: u16 = 0x40;
pub(crate) const SIGNAL_MTU: usize = 48;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Connect,
    Connecting(u8),
    Accept(u8),
    Configure,
    Configuring,
    Open,
    Closed,
}

#[derive(Clone, Copy)]
pub(crate) struct Channels {
    base: u16,
    remote: [u16; 2],
    current: usize,
    active: bool,
    phase: Phase,
    next_id: u8,
    // Both endpoints must finish configuration. A pending response is
    // committed only after the transport accepts the entire ACL packet.
    request: Option<u8>,
    response: Option<u8>,
    answered: bool,
    disconnect: Option<(u8, usize)>,
}

impl Channels {
    pub fn new(base: u16, next_id: u8) -> Self {
        Self {
            base,
            remote: [0; 2],
            current: 0,
            active: false,
            phase: Phase::Idle,
            next_id,
            request: None,
            response: None,
            answered: false,
            disconnect: None,
        }
    }
    pub fn next(&self) -> Self {
        Self::new(self.base.checked_add(2).unwrap_or(DYNAMIC), self.next_id)
    }
    pub fn interrupt(&self) -> u16 {
        self.base + 1
    }
    pub fn ready(&self) -> bool {
        self.phase == Phase::Open
    }
    pub fn start(&mut self) -> Result<(), Error> {
        if self.phase != Phase::Idle || self.current != 0 {
            return Err(Error::Identity);
        }
        self.active = true;
        self.phase = Phase::Connect;
        Ok(())
    }
    pub fn cancel(&mut self) {
        self.phase = Phase::Closed;
        self.disconnect = None;
        self.request = None;
        self.response = None;
    }
    fn advance(&mut self) {
        if self.phase == Phase::Configuring && self.request.is_none() && self.answered {
            if self.current == 0 {
                self.current = 1;
                self.answered = false;
                self.phase = if self.active {
                    Phase::Connect
                } else {
                    Phase::Idle
                };
            } else {
                self.phase = Phase::Open;
            }
        }
    }

    /// Return true when the peer disconnected either half of the HID pair.
    pub fn receive(&mut self, body: &[u8]) -> Result<bool, Error> {
        let [code, id, lo, hi, data @ ..] = body else {
            return Err(Error::Completion);
        };
        if *id == 0
            || usize::from(u16::from_le_bytes([*lo, *hi])) != data.len()
            || body.len() > SIGNAL_MTU
        {
            return Err(Error::Completion);
        }
        let local = self.base + self.current as u16;
        let psm = if self.current == 0 {
            CONTROL
        } else {
            INTERRUPT
        };
        match (*code, self.phase, data) {
            (2, Phase::Idle, [a, b, c, d]) if word(*a, *b) == psm => {
                let cid = word(*c, *d);
                self.check_remote(cid)?;
                self.remote[self.current] = cid;
                self.phase = Phase::Accept(*id);
            }
            (3, Phase::Connecting(expected), [a, b, c, d, r, s, t, u])
                if expected == *id && word(*c, *d) == local =>
            {
                match (word(*r, *s), word(*t, *u)) {
                    (1, 0..=2) => return Ok(false), // pending authentication/authorization
                    (0, 0) => (),
                    _ => {
                        self.cancel();
                        return Err(Error::Completion);
                    }
                }
                let cid = word(*a, *b);
                self.check_remote(cid)?;
                self.remote[self.current] = cid;
                self.phase = Phase::Configure;
            }
            (4, Phase::Configure | Phase::Configuring, [a, b, 0, 0, opts @ ..])
                if word(*a, *b) == local && self.response.is_none() && !self.answered =>
            {
                options(opts)?;
                self.response = Some(*id);
            }
            (5, Phase::Configuring, [a, b, 0, 0, r, s, opts @ ..])
                if self.request == Some(*id) && word(*a, *b) == local =>
            {
                if word(*r, *s) != 0 {
                    self.cancel();
                    return Err(Error::Completion);
                }
                options(opts)?;
                self.request = None;
                self.advance();
            }
            (6, _, [a, b, c, d]) if self.disconnect.is_none() => {
                let index = usize::from(word(*a, *b).wrapping_sub(self.base));
                if word(*c, *d) < DYNAMIC || self.remote.get(index) != Some(&word(*c, *d)) {
                    return Err(Error::Identity);
                }
                self.cancel();
                self.disconnect = Some((*id, index));
                return Ok(true);
            }
            (1, _, [_, _, ..])
                if self.request == Some(*id) || self.phase == Phase::Connecting(*id) =>
            {
                self.cancel();
                return Err(Error::Completion);
            }
            _ => return Err(Error::Completion),
        }
        Ok(false)
    }

    fn check_remote(&self, cid: u16) -> Result<(), Error> {
        if cid < DYNAMIC || self.remote.contains(&cid) {
            return Err(Error::Identity);
        }
        Ok(())
    }
    fn id(&mut self) -> u8 {
        let id = self.next_id;
        self.next_id = id.wrapping_add(1).max(1);
        id
    }
    pub fn flush(
        &mut self,
        handle: u16,
        write: impl FnOnce(&[u8]) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        // Stage progress on a copy so a full controller queue retains both
        // the command identifier and the previous authorization state.
        let mut next = *self;
        let local = self.base + self.current as u16;
        let remote = self.remote[self.current];
        if let Some((id, i)) = self.disconnect {
            send(
                handle,
                7,
                id,
                &[self.base + i as u16, self.remote[i]],
                write,
            )?;
            next.remote[i] = 0;
            next.disconnect = None;
        } else {
            match self.phase {
                Phase::Connect => {
                    let id = next.id();
                    let psm = if self.current == 0 {
                        CONTROL
                    } else {
                        INTERRUPT
                    };
                    send(handle, 2, id, &[psm, local], write)?;
                    next.phase = Phase::Connecting(id);
                }
                Phase::Accept(id) => {
                    send(handle, 3, id, &[local, remote, 0, 0], write)?;
                    next.phase = Phase::Configure;
                }
                Phase::Configure => {
                    let id = next.id();
                    send(handle, 4, id, &[remote, 0], write)?;
                    next.request = Some(id);
                    next.phase = Phase::Configuring;
                }
                Phase::Configuring if let Some(id) = self.response => {
                    send(handle, 5, id, &[remote, 0, 0], write)?;
                    next.response = None;
                    next.answered = true;
                    next.advance();
                }
                _ => return Ok(false),
            }
        }
        *self = next;
        Ok(true)
    }
}

fn word(lo: u8, hi: u8) -> u16 {
    u16::from_le_bytes([lo, hi])
}

// Basic mode uses the default 672-byte MTU. Accept a valid peer receive MTU
// and optional hints. Reject continuations, duplicates and mandatory extensions.
fn options(mut opts: &[u8]) -> Result<(), Error> {
    let mut mtu = false;
    while !opts.is_empty() {
        let [kind, n, tail @ ..] = opts else {
            return Err(Error::Completion);
        };
        let (value, rest) = tail
            .split_at_checked(usize::from(*n))
            .ok_or(Error::Completion)?;
        match (kind & 0x7f, value) {
            (1, [a, b]) if !mtu && word(*a, *b) >= 48 => mtu = true,
            (1, _) => return Err(Error::Completion),
            _ if kind & 0x80 != 0 => (),
            _ => return Err(Error::Completion),
        }
        opts = rest;
    }
    Ok(())
}

fn send(
    handle: u16,
    code: u8,
    id: u8,
    words: &[u16],
    write: impl FnOnce(&[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut packet = [0; 21];
    let len = words.len() * 2;
    // Host to controller: first non-automatically-flushable ACL fragment.
    packet[..13].copy_from_slice(&[
        2,
        handle as u8,
        (handle >> 8) as u8,
        len as u8 + 8,
        0,
        len as u8 + 4,
        0,
        1,
        0,
        code,
        id,
        len as u8,
        0,
    ]);
    for (dst, value) in packet[13..].chunks_exact_mut(2).zip(words) {
        dst.copy_from_slice(&value.to_le_bytes());
    }
    write(&packet[..13 + len])
}

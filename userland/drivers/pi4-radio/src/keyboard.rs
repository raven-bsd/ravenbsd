// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! One operator-approved Classic keyboard. Only the private controller
//! channel supplies HCI events. Console readers receive decoded bytes only.
use crate::l2cap::{Channels, SIGNAL_MTU};
use raven_pi4::bluetooth::{
    Advertisement, Error, HCI_COMMAND_TIMEOUT_MS, KeyboardBond, acl_buffers, acl_payload,
    connection_accept_timeout, le_reports,
};
use usb_hid::{ConsoleInput, KeyEvents, TerminalModes, encode_event};
use zeroize::Zeroizing;

// BR/EDR security sequence from NetBSD sys/netbt/{hci.h,hci_link.c,hci_event.c}.
const AUTH_REQUEST: u8 = 0x11;
const SET_ENCRYPTION: u8 = 0x13;
const LINK_KEY_REPLY: u8 = 0x0b;
const READ_KEY_SIZE: u8 = 0x08;
const MIN_KEY_SIZE: u8 = 7; // Minimum BR/EDR encryption key size checked by NetBSD.
const ACCEPT_CONNECTION: u8 = 0x09;
const REJECT_CONNECTION: u8 = 0x0a;
const REJECT_SYNCHRONOUS_CONNECTION: u8 = 0x2a;
const ACL_LINK: u8 = 1;
const REMAIN_PERIPHERAL: u8 = 1;
const UNACCEPTABLE_ADDRESS: u8 = 0x0f;
const SECURITY_REJECTION: u8 = 0x0e;
// Bluetooth Core, Vol 2 Part C, 2.4.1: LMP Response Timeout.
const LMP_RESPONSE_TIMEOUT_MS: u32 = 30_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BondAuth {
    Idle,
    Accept([u8; 6]),
    AcceptStatus([u8; 6]),
    Connect([u8; 6]),
    RequestAuth,
    AuthStatus,
    KeyRequest,
    KeyReply,
    AuthComplete,
    RequestEncryption,
    EncryptionStatus,
    EncryptionChange,
    ReadKeySize,
    KeySizeComplete,
    Secured,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RejectStage {
    Queued,
    Status,
    Complete,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Rejection {
    peer: [u8; 6],
    link_type: u8,
    stage: RejectStage,
}

impl Rejection {
    fn opcode(self) -> u8 {
        if self.link_type == ACL_LINK {
            REJECT_CONNECTION
        } else {
            REJECT_SYNCHRONOUS_CONNECTION
        }
    }
}

fn connection_response(opcode: u8, peer: [u8; 6], parameter: u8) -> [u8; 11] {
    let mut frame = [1, opcode, 4, 7, 0, 0, 0, 0, 0, 0, parameter];
    frame[4..10].copy_from_slice(&peer);
    frame
}

/// One private controller stream. The largest event is a three-byte H4
/// header plus 255 bytes; the supported HID and signalling frames fit too.
#[derive(Default)]
pub struct ControllerInput {
    decoder: raven_pi4::radio::H4<258>,
    retired: bool,
    max_payload: u16,
    slots: u16,
    pending: u16,
    bond_auth: Option<BondAuth>,
    reply: Option<Zeroizing<[u8; 26]>>,
    rejection: Option<Rejection>,
    accept_timeout_ms: u32,
    auth_deadline: Option<(BondAuth, u64)>,
    reject_deadline: Option<(Rejection, u64)>,
}

impl ControllerInput {
    #[cfg(feature = "firmware")]
    pub(crate) fn is_retired(&self) -> bool {
        self.retired
    }

    /// Query the reset controller before enabling asynchronous receive.
    /// A default stream supports reception only.
    pub fn open(
        uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
    ) -> Result<Self, Error> {
        let (max_payload, slots) = acl_buffers(uart)?;
        Ok(Self {
            max_payload,
            slots,
            ..Self::default()
        })
    }

    /// Bootstrap a platform-owned transport for an already-approved bond.
    /// The host drives authentication and encryption on every ACL.
    pub fn open_private(
        uart: &mut impl FnMut(&[u8], &mut [u8], u32) -> Result<usize, Error>,
    ) -> Result<Self, Error> {
        Ok(Self {
            bond_auth: Some(BondAuth::Idle),
            accept_timeout_ms: connection_accept_timeout(uart)?,
            ..Self::open(uart)?
        })
    }

    /// Limit an IRQ wait by the outstanding protocol deadlines. Call before
    /// waiting and again before consuming an event; a quiet poll does not
    /// renew a deadline, nor does traffic for a different transaction.
    pub fn wait_budget(&mut self, now_ms: u64, limit_ms: u32) -> Result<u32, Error> {
        use BondAuth::*;
        let auth = self.bond_auth.and_then(|phase| {
            let budget = match phase {
                Idle | Secured => return None,
                Accept(_) | Connect(_) => self.accept_timeout_ms,
                KeyRequest | AuthComplete | EncryptionChange => LMP_RESPONSE_TIMEOUT_MS,
                _ => HCI_COMMAND_TIMEOUT_MS,
            };
            Some((phase, budget))
        });
        let reject = self.rejection.map(|rejection| {
            let budget = match rejection.stage {
                RejectStage::Status => HCI_COMMAND_TIMEOUT_MS,
                _ => self.accept_timeout_ms,
            };
            (rejection, budget)
        });
        let limit = limit_ms.min(Self::time_left(&mut self.auth_deadline, auth, now_ms)?);
        Ok(limit.min(Self::time_left(&mut self.reject_deadline, reject, now_ms)?))
    }

    fn time_left<T: Copy + Eq>(
        deadline: &mut Option<(T, u64)>,
        phase: Option<(T, u32)>,
        now_ms: u64,
    ) -> Result<u32, Error> {
        let Some((phase, budget)) = phase else {
            *deadline = None;
            return Ok(u32::MAX);
        };
        let end = match *deadline {
            Some((previous, end)) if previous == phase => end,
            _ => {
                let end = now_ms.saturating_add(u64::from(budget));
                *deadline = Some((phase, end));
                end
            }
        };
        match end.saturating_sub(now_ms) {
            0 => Err(Error::Timeout),
            remaining => Ok(u32::try_from(remaining).unwrap_or(u32::MAX)),
        }
    }

    /// Queue a complete HCI command or signalling frame.
    /// The writer must accept all bytes atomically or consume none.
    pub fn flush(
        &mut self,
        keys: &mut KeyboardService<impl Bonds>,
        write: impl FnOnce(&[u8]) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        if self.retired {
            return Err(Error::Transport);
        }
        use BondAuth::*;
        // Only one command awaiting status/completion. Asynchronous events
        // (Connection Complete, Authentication Complete, etc.) may overlap.
        if self
            .rejection
            .is_some_and(|r| r.stage == RejectStage::Status)
            || matches!(
                self.bond_auth,
                Some(AcceptStatus(_) | AuthStatus | EncryptionStatus | KeySizeComplete)
            )
            || matches!(self.bond_auth, Some(KeyReply)) && self.reply.is_none()
        {
            return Ok(false);
        }
        if let Some(reply) = &self.reply {
            write(reply.as_slice())?;
            self.reply = None;
            return Ok(true);
        }
        if let Some(Accept(peer)) = self.bond_auth {
            write(&connection_response(
                ACCEPT_CONNECTION,
                peer,
                REMAIN_PERIPHERAL,
            ))?;
            self.bond_auth = Some(AcceptStatus(peer));
            return Ok(true);
        }
        let command = match self.bond_auth {
            Some(RequestAuth) => Some((AUTH_REQUEST, 4, 2, AuthStatus)),
            Some(RequestEncryption) => Some((SET_ENCRYPTION, 4, 3, EncryptionStatus)),
            Some(ReadKeySize) => Some((READ_KEY_SIZE, 0x14, 2, KeySizeComplete)),
            _ => None,
        };
        if let Some((opcode, group, parameters, next)) = command {
            let [lo, hi] = keys.handle.ok_or(Error::Identity)?.to_le_bytes();
            let frame = [1, opcode, group, parameters, lo, hi, 1];
            write(&frame[..4 + usize::from(parameters)])?;
            self.bond_auth = Some(next);
            return Ok(true);
        }
        if let Some(rejection) = &mut self.rejection
            && rejection.stage == RejectStage::Queued
        {
            let reason = if rejection.link_type == ACL_LINK {
                UNACCEPTABLE_ADDRESS
            } else {
                SECURITY_REJECTION
            };
            write(&connection_response(
                rejection.opcode(),
                rejection.peer,
                reason,
            ))?;
            rejection.stage = RejectStage::Status;
            return Ok(true);
        }
        if self.pending == self.slots {
            return Ok(false);
        }
        let sent = keys.flush_signal(|p| {
            if p.len() - 5 > usize::from(self.max_payload) {
                return Err(Error::Transport);
            }
            write(p)
        })?;
        if sent {
            self.pending += 1;
        }
        Ok(sent)
    }

    /// Feed FIFO fragments in order. Never scan for a new packet indicator
    /// after a stream failure. Start a fresh stream only after recovery.
    pub fn receive(
        &mut self,
        keys: &mut KeyboardService<impl Bonds>,
        bytes: Result<&[u8], Error>,
        emit: impl FnMut(KeyEvents),
    ) -> Result<(), Error> {
        self.receive_with_discovery(keys, bytes, emit, |_| {})
    }

    /// Keep observations separate from the single authenticated Classic ACL.
    pub fn receive_with_discovery(
        &mut self,
        keys: &mut KeyboardService<impl Bonds>,
        bytes: Result<&[u8], Error>,
        mut emit: impl FnMut(KeyEvents),
        mut observe: impl FnMut(Advertisement<'_>),
    ) -> Result<(), Error> {
        if self.retired {
            return Err(Error::Transport);
        }
        let result = bytes.and_then(|bytes| {
            for &byte in bytes {
                let Some(frame) = self.decoder.push(byte).map_err(|_| Error::Completion)? else {
                    continue;
                };
                match frame {
                    [4, 0x3e, ..] => le_reports(frame, &mut observe)?,
                    // Number Of Completed Packets, one live ACL. A count for
                    // another handle must never authorize this link's TX.
                    [4, 0x13, 5, 1, a, b, c, d]
                        if keys.handle == Some(u16::from_le_bytes([*a, *b])) =>
                    {
                        self.pending = self
                            .pending
                            .checked_sub(u16::from_le_bytes([*c, *d]))
                            .ok_or(Error::Completion)?;
                    }
                    [4, 0x13, ..] => return Err(Error::Completion),
                    [4, 5, ..] => {
                        emit(keys.packet(frame)?);
                        self.pending = 0;
                        self.reply = None;
                        if self.bond_auth.is_some() {
                            self.bond_auth = Some(BondAuth::Idle);
                        }
                    }
                    [2, ..] => emit(keys.packet(frame)?),
                    _ if let Some(mut phase) = self.bond_auth => {
                        if !Self::rejected_event(&mut self.rejection, frame)? {
                            phase = Self::bond_event(
                                &mut self.reply,
                                &mut self.rejection,
                                keys,
                                phase,
                                frame,
                            )?;
                        }
                        self.bond_auth = Some(phase);
                    }
                    [4, 3, ..] => keys.connect(frame)?,
                    _ => emit(keys.packet(frame)?),
                }
            }
            Ok(())
        });
        if result.is_err() {
            emit(self.retire(keys));
        }
        result
    }

    fn rejected_event(rejection: &mut Option<Rejection>, frame: &[u8]) -> Result<bool, Error> {
        let Some(pending) = rejection else {
            return Ok(false);
        };
        match (pending.stage, frame) {
            (RejectStage::Status, [4, 0x0f, 4, status, 1..=255, opcode, 4])
                if *opcode == pending.opcode() =>
            {
                if *status != 0 {
                    return Err(Error::Completion);
                }
                pending.stage = RejectStage::Complete;
                Ok(true)
            }
            (RejectStage::Complete, [4, 3, 11, 1..=255, _, _, a, b, c, d, e, f, ACL_LINK, _])
                if pending.link_type == ACL_LINK && pending.peer == [*a, *b, *c, *d, *e, *f] =>
            {
                *rejection = None;
                Ok(true)
            }
            (RejectStage::Complete, [4, 0x2c, 17, 1..=255, _, _, a, b, c, d, e, f, ..])
                if pending.link_type != ACL_LINK && pending.peer == [*a, *b, *c, *d, *e, *f] =>
            {
                *rejection = None;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn bond_event(
        reply: &mut Option<Zeroizing<[u8; 26]>>,
        rejection: &mut Option<Rejection>,
        keys: &mut KeyboardService<impl Bonds>,
        phase: BondAuth,
        frame: &[u8],
    ) -> Result<BondAuth, Error> {
        use BondAuth::*;
        let next = match (phase, frame) {
            (_, [4, 4, 10, a, b, c, d, e, f, _, _, _, link_type @ 0..=2]) => {
                let peer = [*a, *b, *c, *d, *e, *f];
                if phase == Idle && *link_type == ACL_LINK && keys.has_bond(peer)? {
                    Accept(peer)
                } else {
                    if rejection.is_some()
                        || *link_type == ACL_LINK
                            && matches!(phase, Accept(p) | AcceptStatus(p) | Connect(p) if p == peer)
                    {
                        return Err(Error::Completion);
                    }
                    *rejection = Some(Rejection {
                        peer,
                        link_type: *link_type,
                        stage: RejectStage::Queued,
                    });
                    phase
                }
            }
            (AcceptStatus(peer), [4, 0x0f, 4, status, 1..=255, ACCEPT_CONNECTION, 4]) => {
                if *status == 0 { Connect(peer) } else { Idle }
            }
            (Connect(peer), [4, 3, 11, status, _, _, addr @ .., ACL_LINK, _]) if addr == peer => {
                if *status == 0 {
                    keys.connect(frame)?;
                    RequestAuth
                } else {
                    Idle
                }
            }
            (AuthStatus, [4, 0x0f, 4, 0, 1..=255, AUTH_REQUEST, 4]) => KeyRequest,
            (KeyRequest, [4, 0x17, 6, peer @ ..]) => {
                *reply = Some(keys.key_reply(peer)?);
                KeyReply
            }
            (KeyReply, [4, 14, 10, 1..=255, LINK_KEY_REPLY, 4, 0, peer @ ..])
                if reply.is_none() =>
            {
                keys.key_reply_complete(peer)?;
                AuthComplete
            }
            (AuthComplete, [4, 6, 3, 0, ..]) => {
                keys.packet(frame)?;
                RequestEncryption
            }
            (EncryptionStatus, [4, 0x0f, 4, 0, 1..=255, SET_ENCRYPTION, 4]) => EncryptionChange,
            (EncryptionChange, [4, 8, 4, 0, _, _, 1 | 2]) => {
                // Record the controller event, but keep the console gated
                // until the key size completion confirms the same handle.
                keys.keyboard.event(frame)?;
                ReadKeySize
            }
            (
                KeySizeComplete,
                [
                    4,
                    14,
                    7,
                    1..=255,
                    READ_KEY_SIZE,
                    0x14,
                    0,
                    lo,
                    hi,
                    MIN_KEY_SIZE..=16,
                ],
            ) if keys.handle == Some(u16::from_le_bytes([*lo, *hi])) => {
                keys.keyboard.verified(
                    keys.approved.ok_or(Error::Identity)?,
                    u16::from_le_bytes([*lo, *hi]),
                )?;
                keys.security.encrypted = true;
                Secured
            }
            _ => return Err(Error::Identity),
        };
        Ok(next)
    }

    pub(crate) fn retire(&mut self, keys: &mut KeyboardService<impl Bonds>) -> KeyEvents {
        if self.retired {
            return KeyEvents::default();
        }
        self.retired = true;
        self.reply = None;
        self.rejection = None;
        keys.disconnect()
    }
}

/// Trusted storage/transport owner. `reply` must submit the stored link
/// key to the controller for this peer or return an error.
pub trait Bonds {
    /// True for a previously approved authenticated key. Fail closed on IO errors.
    fn contains(&self, address: [u8; 6]) -> Result<bool, Error>;
    /// Insert a new bond atomically; never overwrite an existing one.
    fn store(&mut self, address: [u8; 6], key: &[u8; 16]) -> Result<(), Error>;
    /// Handle one HCI Link Key Request without exposing the key to readers.
    fn reply(&mut self, address: [u8; 6]) -> Result<(), Error>;
    /// Borrow the authenticated key solely to encode a reply on the private
    /// controller transport. Stores without direct access fail closed.
    fn with_link_key(
        &mut self,
        _address: [u8; 6],
        _send: impl FnOnce(&[u8; 16]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        Err(Error::Identity)
    }
    /// Revoke the stored credential on operator request.
    fn remove(&mut self, address: [u8; 6]) -> Result<(), Error>;
}

// NetBSD sys/netbt/hci_link.c: keep one incomplete L2CAP frame per
// connection. This profile accepts signalling and HID boot reports only.
// Retain the H4 header so complete and fragmented input take the same path.
struct Acl {
    frame: [u8; 9 + SIGNAL_MTU],
    used: usize,
    end: usize,
}

impl Default for Acl {
    fn default() -> Self {
        Self {
            frame: [0; 9 + SIGNAL_MTU],
            used: 0,
            end: 0,
        }
    }
}

impl Acl {
    fn push<'a>(
        &'a mut self,
        handle: u16,
        channels: &Channels,
        packet: &'a [u8],
    ) -> Result<Option<&'a [u8]>, Error> {
        // Any malformed fragment aborts the partial frame. A new start
        // replaces an incomplete frame, including after a controller flush.
        let used = core::mem::take(&mut self.used);
        let [2, lo, hi, a, b, payload @ ..] = packet else {
            return Err(Error::Completion);
        };
        if payload.is_empty() || usize::from(u16::from_le_bytes([*a, *b])) != payload.len() {
            return Err(Error::Completion);
        }
        let tag = u16::from_le_bytes([*lo, *hi]);
        let next = if tag == handle | 0x2000 {
            let [c, d, e, f, ..] = payload else {
                return Err(Error::Completion);
            };
            let len = usize::from(u16::from_le_bytes([*c, *d]));
            let cid = u16::from_le_bytes([*e, *f]);
            if cid == 1 {
                if !(4..=SIGNAL_MTU).contains(&len) {
                    return Err(Error::Completion);
                }
            } else if !channels.ready() || cid != channels.interrupt() || len != 10 {
                return Err(Error::Identity);
            }
            self.end = 9 + len;
            if packet.len() == self.end {
                return Ok(Some(packet));
            }
            if packet.len() > self.end {
                return Err(Error::Completion);
            }
            self.frame[..packet.len()].copy_from_slice(packet);
            packet.len()
        } else if tag == handle | 0x1000 && used != 0 {
            let next = used + payload.len();
            if next > self.end {
                return Err(Error::Completion);
            }
            self.frame[used..next].copy_from_slice(payload);
            next
        } else {
            return Err(Error::Completion);
        };
        if next < self.end {
            self.used = next;
            return Ok(None);
        }
        self.frame[3..5].copy_from_slice(&((next - 5) as u16).to_le_bytes());
        Ok(Some(&self.frame[..next]))
    }
}

#[derive(Default)]
struct Security {
    acl: Acl,
    store_failed: bool,
    paired: bool,
    pending: Option<Zeroizing<[u8; 16]>>,
    replied: bool,
    awaiting_reply: bool,
    authenticated: bool,
    encrypted: bool,
}
impl Security {
    fn verified(&self) -> bool {
        self.replied && self.authenticated && self.encrypted
    }
}

/// One open `btkbd:console` or `btkbd:modes` file kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConsoleFile {
    /// Readiness probe.
    Root,
    /// Queued terminal input bytes.
    Console,
    /// Console terminal cursor/keypad mode byte.
    Modes,
}

/// Connection state and a bounded queue of pressed keys.
pub struct KeyboardService<B> {
    bonds: B,
    keyboard: KeyboardBond,
    approved: Option<[u8; 6]>,
    pending_removal: Option<[u8; 6]>,
    handle: Option<u16>,
    security: Security,
    channels: Channels,
    console: ConsoleInput,
    modes: TerminalModes,
    pub(crate) files: raven_scheme::OpenTable<ConsoleFile>,
    #[cfg(any(target_os = "none", target_os = "ravenbsd"))]
    pub(crate) readers: raven_rt::input::InputEvents,
}

impl<B: Bonds> KeyboardService<B> {
    /// Start with no approval or attached keyboard.
    pub fn new(bonds: B) -> Self {
        Self {
            bonds,
            keyboard: KeyboardBond::default(),
            approved: None,
            pending_removal: None,
            handle: None,
            security: Security::default(),
            channels: Channels::new(0x40, 1),
            console: ConsoleInput::new(),
            modes: TerminalModes::NORMAL,
            files: raven_scheme::OpenTable::new(),
            #[cfg(any(target_os = "none", target_os = "ravenbsd"))]
            readers: raven_rt::input::InputEvents::empty(),
        }
    }
    /// Called by the trusted operator interface only.
    pub fn approve(&mut self, address: [u8; 6]) -> Result<(), Error> {
        if self.pending_removal.is_some() {
            return Err(Error::Transport);
        }
        self.keyboard.approve(address)?;
        self.approved = Some(address);
        Ok(())
    }

    fn has_bond(&self, address: [u8; 6]) -> Result<bool, Error> {
        if self.approved != Some(address) {
            return Ok(false);
        }
        self.bonds.contains(address)
    }

    #[cfg(feature = "firmware")]
    pub(crate) fn has_approved_bond(&self) -> Result<bool, Error> {
        match self.approved {
            Some(peer) => self.has_bond(peer),
            None => Ok(false),
        }
    }

    /// Reserve a fresh pair of local channel IDs for this ACL connection.
    pub fn connect(&mut self, event: &[u8]) -> Result<(), Error> {
        self.keyboard.connect(event, self.channels.interrupt())?;
        self.handle = Some(u16::from_le_bytes([event[4], event[5]]));
        self.security = Security::default();
        Ok(())
    }
    /// Initiate control then interrupt setup. Alternatively, wait for the
    /// bonded keyboard to initiate both channels on reconnect.
    pub fn start_hid(&mut self) -> Result<(), Error> {
        if !self.security.verified() {
            return Err(Error::Identity);
        }
        self.channels.start()
    }
    /// Transmit at most one private signalling SDU. Retry only when the
    /// transport accepted no bytes. Reset the link after partial writes.
    pub fn flush_signal(
        &mut self,
        write: impl FnOnce(&[u8]) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        if !self.security.verified() {
            return Ok(false);
        }
        self.channels
            .flush(self.handle.ok_or(Error::Identity)?, write)
    }
    fn disconnect(&mut self) -> KeyEvents {
        self.console.clear();
        self.handle = None;
        self.security = Security::default();
        self.channels = self.channels.next();
        self.keyboard.disconnect()
    }
    /// Revoke live input first. On storage failure retain the removal target
    /// and deny reapproval until a subsequent forget succeeds.
    #[must_use = "deliver key releases and check that persistent removal succeeded"]
    pub fn forget(&mut self) -> (KeyEvents, Result<(), Error>) {
        let releases = self.disconnect();
        let _ = self.keyboard.forget();
        if let Some(peer) = self.approved.take().or(self.pending_removal) {
            self.pending_removal = Some(peer);
            if let Err(error) = self.bonds.remove(peer) {
                return (releases, Err(error));
            }
            self.pending_removal = None;
        }
        (releases, Ok(()))
    }
    /// Drain the read-only console queue.
    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        self.console.read(buf)
    }

    /// Current application cursor/keypad mode state.
    #[must_use]
    pub const fn terminal_modes(&self) -> TerminalModes {
        self.modes
    }

    /// Apply a one-byte wire mode update from `btkbd:modes`.
    pub(crate) fn apply_terminal_modes(&mut self, bytes: &[u8]) -> Option<usize> {
        if bytes.len() != 1 {
            return None;
        }
        self.modes = TerminalModes::from_wire(bytes[0])?;
        Some(1)
    }

    fn key_reply(&mut self, peer: &[u8]) -> Result<Zeroizing<[u8; 26]>, Error> {
        let address = self
            .approved
            .filter(|addr| addr == peer)
            .ok_or(Error::Identity)?;
        let s = &mut self.security;
        if self.handle.is_none()
            || s.store_failed
            || s.paired
            || s.replied
            || s.authenticated
            || s.awaiting_reply
        {
            return Err(Error::Identity);
        }
        let mut frame = Zeroizing::new([0; 26]);
        frame[..4].copy_from_slice(&[1, LINK_KEY_REPLY, 4, 22]);
        frame[4..10].copy_from_slice(&address);
        self.bonds.with_link_key(address, |key| {
            frame[10..].copy_from_slice(key);
            Ok(())
        })?;
        s.awaiting_reply = true;
        Ok(frame)
    }

    fn key_reply_complete(&mut self, peer: &[u8]) -> Result<(), Error> {
        let s = &mut self.security;
        if self.approved.as_ref().map(|addr| addr.as_slice()) != Some(peer)
            || self.handle.is_none()
            || !s.awaiting_reply
        {
            return Err(Error::Identity);
        }
        s.awaiting_reply = false;
        s.replied = true;
        Ok(())
    }

    /// Process one complete H4 packet. A reconnect always requires a
    /// fresh key exchange even if the controller recycled the ACL handle.
    pub fn packet(&mut self, p: &[u8]) -> Result<KeyEvents, Error> {
        let peer = self.approved.ok_or(Error::Identity)?;
        let handle = self.handle.ok_or(Error::Identity)?;
        let s = &mut self.security;
        // A failed commit can have an uncertain outcome. Consume the key
        // notification and require a new ACL before any further exchange.
        if s.store_failed && !matches!(p, [4, 5, ..]) {
            return Err(Error::Transport);
        }
        match p {
            [2, ..] => {
                if !s.verified() {
                    return Err(Error::Identity);
                }
                let Some(p) = s.acl.push(handle, &self.channels, p)? else {
                    return Ok(KeyEvents::default());
                };
                let (cid, body) = acl_payload(handle, p)?;
                if cid == 1 {
                    if self.channels.receive(body)? {
                        self.console.clear();
                        return Ok(self.keyboard.release_input());
                    }
                    return Ok(KeyEvents::default());
                }
                if !self.channels.ready() {
                    return Err(Error::Identity);
                }
                let events = self.keyboard.input(p)?;
                #[cfg(any(target_os = "none", target_os = "ravenbsd"))]
                let empty = self.console.is_empty();
                for event in events.iter() {
                    if event.pressed
                        && let Some(encoded) = encode_event(event, self.modes)
                    {
                        for &byte in encoded.as_slice() {
                            self.console.push(byte);
                        }
                    }
                }
                #[cfg(any(target_os = "none", target_os = "ravenbsd"))]
                if empty && !self.console.is_empty() {
                    self.readers.notify();
                }
                return Ok(events);
            }
            [4, 0x36, 7, status, addr @ ..] if addr == peer => {
                if *status != 0
                    || s.replied
                    || s.awaiting_reply
                    || s.paired
                    || self.bonds.contains(peer)?
                {
                    s.pending = None;
                    s.paired = false;
                    return Err(Error::Identity);
                }
                s.paired = true;
            }
            // Authenticated P-192/P-256 combination keys only. Never
            // promote a debug, legacy, changed or unauthenticated key.
            [4, 0x18, 23, body @ ..]
                if body.len() == 23
                    && body[..6] == peer
                    && s.paired
                    && matches!(body[22], 5 | 8)
                    && !s.replied
                    && s.pending.is_none() =>
            {
                s.pending = Some(Zeroizing::new(
                    body[6..22].try_into().map_err(|_| Error::Identity)?,
                ));
            }
            [4, 0x17, 6, addr @ ..]
                if addr == peer && !s.paired && !s.replied && !s.authenticated =>
            {
                self.bonds.reply(peer)?;
                s.replied = true;
            }
            [4, kind @ (5 | 6 | 8), _, status, _, _, rest @ ..] => {
                let keys = self.keyboard.event(p)?;
                if *kind == 5 || *status != 0 || (*kind == 8 && !matches!(rest, [1 | 2])) {
                    if *kind == 5 {
                        self.handle = None;
                        self.channels = self.channels.next();
                    } else {
                        self.channels.cancel();
                    }
                    *s = Security::default();
                    self.console.clear();
                    return Ok(keys);
                }
                if *kind == 6 {
                    s.authenticated = true;
                } else {
                    s.encrypted = true;
                }
            }
            _ => return Err(Error::Identity),
        }
        if s.authenticated && s.encrypted {
            if let Some(key) = s.pending.take() {
                if let Err(error) = self.bonds.store(peer, &key) {
                    *s = Security {
                        store_failed: true,
                        ..Security::default()
                    };
                    return Err(error);
                }
                s.replied = true;
            }
            if s.replied {
                self.keyboard.verified(peer, handle)?;
            }
        }
        Ok(KeyEvents::default())
    }
}

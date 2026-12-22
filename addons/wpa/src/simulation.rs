// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! In-memory hostapd authenticator and SDPCM firmware for host and QEMU.
use super::*;
use pi4_radio::wlan::Wlan;
use raven_pi4::sdio::Sdpcm;

pub const MAC: [u8; 6] = [2, 0, 0, 0, 0, 2];
pub const AP: [u8; 6] = [2, 1, 2, 3, 4, 5];
pub const SSID: &[u8] = b"RavenBSD-fixture";
pub const PASS: &[u8] = b"simulated-network";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    WrongPassphrase,
    RejectPairwise,
    RejectGroup,
    RekeyFailure,
    RekeyTimeout,
    Reconnect,
}

unsafe extern "C" {
    fn raven_ap_new(
        mac: *const u8,
        client: *const u8,
        pmk: *const u8,
        ie: *mut u8,
        len: *mut usize,
    ) -> *mut c_void;
    fn raven_ap_free(ap: *mut c_void);
    fn raven_ap_start(ap: *mut c_void, ie: *const u8, len: usize) -> c_int;
    fn raven_ap_next(ap: *mut c_void, frame: *mut u8) -> c_int;
    fn raven_ap_receive(ap: *mut c_void, frame: *const u8, len: usize) -> c_int;
    fn raven_ap_rekey(ap: *mut c_void) -> c_int;
    fn raven_wpa_expire(s: *mut c_void) -> c_int;
    fn raven_ap_rejected(ap: *mut c_void) -> c_int;
    fn raven_ap_confirm(ap: *mut c_void, idx: u32, key: *const u8) -> c_int;
}

pub struct FirmwareKeys {
    ap: *mut c_void,
    case: Scenario,
    slots: [Option<Zeroizing<[u8; 16]>>; 4],
    groups: u8,
    group_index: u8,
    denied: bool,
}
impl Drop for FirmwareKeys {
    fn drop(&mut self) {
        // SAFETY: uniquely owned AP, dropped before Wpa's runtime.
        unsafe { raven_ap_free(self.ap) }
    }
}
impl KeyStore for FirmwareKeys {
    fn install(
        &mut self,
        peer: Association,
        idx: u8,
        key: &[u8; 16],
        _: &[u8; 6],
    ) -> Result<(), Error> {
        if peer.bssid != AP {
            return Err(Error::Protocol);
        }
        if (idx == 0 && self.case == Scenario::RejectPairwise)
            || (idx != 0
                && (self.case == Scenario::RejectGroup
                    || (self.case == Scenario::RekeyFailure && self.groups > 0)))
        {
            self.denied = true;
            return Err(Error::Firmware);
        }
        if idx != 0 {
            self.groups += 1;
            self.group_index = idx;
        }
        self.slots[usize::from(idx)] = Some(Zeroizing::new(*key));
        Ok(())
    }
    fn clear(&mut self, _: Association) {
        self.slots = Default::default();
    }
}
type Station<'a> = Wlan<'a, Wpa<FirmwareKeys>>;

#[derive(Default)]
pub struct Wire {
    rx: u8,
    tx: u8,
    pending: bool,
}
impl Wire {
    // Both the synchronous AP and the guest's single outstanding virtio
    // descriptor have one slot. RX cannot free a busy TX slot.
    fn header(&mut self, len: u16, channel: u8, available: bool) -> [u8; 12] {
        let mut h = [0; 12];
        h[..2].copy_from_slice(&len.to_le_bytes());
        h[2..4].copy_from_slice(&(!len).to_le_bytes());
        h[4] = self.rx;
        self.rx = self.rx.wrapping_add(1);
        h[5] = channel;
        h[7] = h.len() as u8;
        h[9] = self.tx.wrapping_add(u8::from(available && !self.pending));
        h
    }

    /// Called after the AP or virtio consumer has taken the frame.
    pub fn complete(&mut self, wlan: &mut Station<'_>) -> Result<(), Error> {
        if self.pending {
            self.pending = false;
            wlan.receive(&self.header(12, 1, true))?;
        }
        Ok(())
    }

    pub fn receive(
        &mut self,
        wlan: &mut Station<'_>,
        channel: u8,
        data: &[u8],
    ) -> Result<(), Error> {
        let mut p = [0u8; 1536];
        if data.len() > 1514 {
            return Err(Error::Range);
        }
        let n = (16 + data.len()) as u16;
        p[..12].copy_from_slice(&self.header(n, channel, true));
        p[12] = 0x20;
        p[16..usize::from(n)].copy_from_slice(data);
        wlan.receive(&p[..usize::from(n)])
    }
    pub fn send(
        &mut self,
        p: &[u8],
        write: impl FnOnce(&[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.pending {
            return Err(Error::NoCredit);
        }
        if p.len() < 16 || p[4] != self.tx || p[5] != 2 || p[12] != 0x20 {
            return Err(Error::Protocol);
        }
        let n = usize::from(u16::from_le_bytes([p[0], p[1]]));
        write(p.get(16..n).ok_or(Error::Range)?)?;
        self.tx = self.tx.wrapping_add(1);
        self.pending = true;
        Ok(())
    }
    fn closed(&mut self, wlan: &mut Station<'_>) -> Result<(), Error> {
        let mut data = [0; 19];
        data[..6].copy_from_slice(&MAC);
        data[6..12].copy_from_slice(&AP);
        data[12] = 8;
        if wlan.info().link
            || self.receive(wlan, 2, &data) != Err(Error::Protocol)
            || wlan
                .supplicant()
                .driver
                .keys
                .slots
                .iter()
                .any(Option::is_some)
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }
    fn incoming(&mut self, wlan: &mut Station<'_>) -> Result<(), Error> {
        let mut frame = [0; 1514];
        let ap = wlan.supplicant().driver.keys.ap;
        // SAFETY: live AP and event loop; next copies at most one Ethernet frame.
        let n = unsafe {
            if raven_wpa_timers() != 0 {
                return Err(Error::Timeout);
            }
            raven_ap_next(ap, frame.as_mut_ptr())
        };
        if n < 0 {
            return Err(Error::Timeout);
        }
        self.receive(wlan, 2, &frame[..n as usize])
    }
    fn outgoing(&mut self, wlan: &mut Station<'_>) -> Result<(), Error> {
        let ap = wlan.supplicant().driver.keys.ap;
        // Stall the queued reply at the SDPCM window, then replenish
        // credits without supplying a BCDC event or rotating keys.
        wlan.receive(&self.header(12, 1, false))?;
        if wlan.flush_eapol(|_| Err(Error::Protocol)) != Err(Error::NoCredit) {
            return Err(Error::Protocol);
        }
        wlan.receive(&self.header(12, 1, true))?;
        if !wlan.flush_eapol(|p| {
            self.send(p, |frame| {
                // SAFETY: AP uses a private copy and never invokes the station.
                if unsafe { raven_ap_receive(ap, frame.as_ptr(), frame.len()) } != 0 {
                    return Err(Error::Protocol);
                }
                Ok(())
            })
        })? {
            return Err(Error::Protocol);
        }
        self.complete(wlan)
    }
    fn confirmed(&self, wlan: &Station<'_>) -> Result<(), Error> {
        let d = &wlan.supplicant().driver.keys;
        // SAFETY: the live AP compares exactly 16 bytes without exporting keys.
        let matches = |idx: usize| {
            d.slots[idx]
                .as_ref()
                .is_some_and(|k| unsafe { raven_ap_confirm(d.ap, idx as u32, k.as_ptr()) == 1 })
        };
        if !wlan.info().link
            || !matches(0)
            || d.group_index == 0
            || !matches(usize::from(d.group_index))
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }
    fn rejected_install(&mut self, wlan: &mut Station<'_>) -> Result<(), Error> {
        if self.incoming(wlan) != Err(Error::Firmware)
            || !wlan.supplicant().driver.keys.denied
            || wlan.supplicant().reply().is_some()
        {
            return Err(Error::Protocol);
        }
        self.closed(wlan)
    }
    fn expire(&mut self, wlan: &mut Station<'_>) -> Result<(), Error> {
        let sm = wlan.supplicant().sm;
        // SAFETY: shorten an existing donor deadline, never fabricate a result.
        if sm.is_null()
            || unsafe { raven_wpa_expire(sm) } != 1
            || wlan.poll_auth() != Err(Error::Timeout)
            || wlan.supplicant().reply().is_some()
        {
            return Err(Error::Protocol);
        }
        self.closed(wlan)
    }
    pub fn exercise<'a>(
        &mut self,
        case: Scenario,
        region: &'a mut [u8],
    ) -> Result<Station<'a>, Error> {
        let client = derive(
            SSID,
            if case == Scenario::WrongPassphrase {
                b"wrong-fixture"
            } else {
                PASS
            },
        )?;
        self.exchange(case, region, client)
    }

    /// Use the stored station credential against the independent fixture AP.
    pub fn exercise_protected<'a>(
        &mut self,
        profile: &credentials::Network<impl pi4_radio::storage::Slot<{ credentials::RECORD_LEN }>>,
        region: &'a mut [u8],
    ) -> Result<Station<'a>, Error> {
        self.exchange(Scenario::Reconnect, region, profile.unlock(SSID, AP)?)
    }

    fn exchange<'a>(
        &mut self,
        case: Scenario,
        region: &'a mut [u8],
        client: Zeroizing<[u8; 32]>,
    ) -> Result<Station<'a>, Error> {
        *self = Self::default();
        let runtime = Runtime::acquire()?;
        let pmk = derive(SSID, PASS)?;
        let mut beacon = [0; 257];
        let mut n = beacon.len();
        // SAFETY: all input lengths are fixed, beacon capacity is supplied in n.
        let ap = unsafe {
            raven_ap_new(
                AP.as_ptr(),
                MAC.as_ptr(),
                pmk.as_ptr(),
                beacon.as_mut_ptr(),
                &mut n,
            )
        };
        if ap.is_null() {
            return Err(Error::Firmware);
        }
        let keys = FirmwareKeys {
            ap,
            case,
            slots: Default::default(),
            groups: 0,
            group_index: 0,
            denied: false,
        };
        let auth = Wpa::configure(runtime, MAC, AP, client, &beacon[..n], keys)?;
        let bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 }))?;
        let mut wlan = Wlan::new(MAC, bus, auth, region)?;
        let mut event = [0; 72];
        event[12..14].copy_from_slice(&[0x88, 0x6c]);
        event[19..24].copy_from_slice(&[0, 16, 24, 0, 1]);
        event[31] = 16;
        event[48..54].copy_from_slice(&AP);
        for round in 0..2 {
            event[27] = 1;
            self.receive(&mut wlan, 1, &event)?;
            self.closed(&mut wlan)?;
            let ie = wlan.supplicant().association_ie();
            // SAFETY: AP copies the station IE before returning.
            if unsafe { raven_ap_start(ap, ie.as_ptr(), ie.len()) } != 0 {
                return Err(Error::Protocol);
            }
            self.incoming(&mut wlan)?;
            self.outgoing(&mut wlan)?;
            self.closed(&mut wlan)?;
            if case == Scenario::WrongPassphrase {
                // Require the real hostapd PSK failure callback.
                if unsafe { raven_ap_rejected(ap) } != 1 {
                    return Err(Error::Protocol);
                }
                self.expire(&mut wlan)?;
                return Ok(wlan);
            }
            if matches!(case, Scenario::RejectPairwise | Scenario::RejectGroup) {
                self.rejected_install(&mut wlan)?;
                return Ok(wlan);
            }
            self.incoming(&mut wlan)?;
            if wlan.info().link {
                return Err(Error::Protocol);
            }
            self.outgoing(&mut wlan)?;
            self.confirmed(&wlan)?;
            if round == 1 {
                break;
            }
            // SAFETY: request GTK rotation on this authenticated AP.
            if unsafe { raven_ap_rekey(ap) } != 0 {
                return Err(Error::Protocol);
            }
            if case == Scenario::RekeyFailure {
                self.rejected_install(&mut wlan)?;
                return Ok(wlan);
            }
            self.incoming(&mut wlan)?;
            if case == Scenario::RekeyTimeout {
                if wlan.flush_eapol(|_| Err(Error::NoCredit)) != Err(Error::NoCredit) {
                    return Err(Error::Protocol);
                }
                self.expire(&mut wlan)?;
                return Ok(wlan);
            }
            self.outgoing(&mut wlan)?;
            self.confirmed(&wlan)?;
            if wlan.supplicant().driver.keys.groups != 2 {
                return Err(Error::Protocol);
            }
            event[27] = 0;
            self.receive(&mut wlan, 1, &event)?;
            self.closed(&mut wlan)?;
        }
        Ok(wlan)
    }
}

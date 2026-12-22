// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! WPA2-Personal integration with the NetBSD hostap distribution.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    ffi::{c_int, c_void},
    ptr,
    sync::atomic::{AtomicBool, Ordering},
};
use pi4_radio::wlan::{Decision, Supplicant};
use raven_pi4::{bcdc::Association, sdio::Error};
use zeroize::{Zeroize, Zeroizing};

pub mod credentials;
#[cfg(target_os = "none")]
mod guest;
#[cfg(feature = "simulated-ap")]
pub mod simulation;

type Install = unsafe extern "C" fn(*mut c_void, u32, *const [u8; 16], *const [u8; 6]) -> c_int;
unsafe extern "C" {
    fn eloop_init() -> c_int;
    fn eloop_destroy();
    fn raven_wpa_timers() -> c_int;
    fn raven_wpa_failed(s: *mut c_void) -> c_int;
    fn raven_wpa_sent(s: *mut c_void);
    fn raven_wpa_psk(pass: *const u8, ssid: *const u8, len: usize, pmk: *mut u8) -> c_int;
    fn raven_wpa_new(
        mac: *const u8,
        ap: *const u8,
        pmk: *const u8,
        rsne: *const u8,
        len: usize,
        ie: *mut u8,
        size: *mut usize,
    ) -> *mut c_void;
    fn raven_wpa_free(s: *mut c_void);
    fn raven_wpa_rx(
        s: *mut c_void,
        frame: *const u8,
        len: usize,
        reply: *mut u8,
        driver: *mut c_void,
        install: Install,
        complete: *mut c_int,
    ) -> c_int;
}

/// Private firmware operations. Success requires controller acknowledgement.
/// Index zero is pairwise; indices 1..=3 are group receive keys.
pub trait KeyStore {
    fn install(
        &mut self,
        peer: Association,
        index: u8,
        key: &[u8; 16],
        rsc: &[u8; 6],
    ) -> Result<(), Error>;
    /// Remove all keys, or disable the controller until reset on failure.
    fn clear(&mut self, peer: Association);
}

struct Driver<K> {
    keys: K,
    peer: Option<Association>,
}
unsafe extern "C" fn install<K: KeyStore>(
    ctx: *mut c_void,
    idx: u32,
    key: *const [u8; 16],
    seq: *const [u8; 6],
) -> c_int {
    // SAFETY: raven_wpa_rx borrows this driver exclusively and set_key
    // checks both input sizes and pointers before synchronous dispatch.
    let (d, key, seq) = unsafe { (&mut *ctx.cast::<Driver<K>>(), &*key, &*seq) };
    let Some(peer) = d.peer else { return -1 };
    if idx > 3 || d.keys.install(peer, idx as u8, key, seq).is_err() {
        return -1;
    }
    0
}

fn derive(ssid: &[u8], pass: &[u8]) -> Result<Zeroizing<[u8; 32]>, Error> {
    if !(1..=32).contains(&ssid.len())
        || !(8..=63).contains(&pass.len())
        || !pass.iter().all(|c| (32..=126).contains(c))
    {
        return Err(Error::Range);
    }
    let mut text = Zeroizing::new([0u8; 64]);
    text[..pass.len()].copy_from_slice(pass);
    let mut pmk = Zeroizing::new([0; 32]);
    // SAFETY: text is NUL terminated; the donor writes exactly PMK_LEN bytes.
    if unsafe { raven_wpa_psk(text.as_ptr(), ssid.as_ptr(), ssid.len(), pmk.as_mut_ptr()) } != 0 {
        return Err(Error::Firmware);
    }
    Ok(pmk)
}

// The donor event loop is process-global. One controller per host process.
static ACTIVE: AtomicBool = AtomicBool::new(false);
struct Runtime;
impl Runtime {
    fn acquire() -> Result<Self, Error> {
        if ACTIVE.swap(true, Ordering::Acquire) {
            return Err(Error::NoCredit);
        }
        // SAFETY: ACTIVE excludes all other event loops.
        if unsafe { eloop_init() } != 0 {
            ACTIVE.store(false, Ordering::Release);
            return Err(Error::Firmware);
        }
        Ok(Self)
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: all machines have been deinitialized before the runtime.
        unsafe { eloop_destroy() };
        ACTIVE.store(false, Ordering::Release);
    }
}

/// One configured WPA2-PSK/CCMP network, with a pinned BSSID and beacon RSNE.
pub struct Wpa<K: KeyStore> {
    mac: [u8; 6],
    ap: [u8; 6],
    pmk: Zeroizing<[u8; 32]>,
    rsne: [u8; 257],
    rsne_len: usize,
    ie: [u8; 257],
    ie_len: usize,
    sm: *mut c_void,
    driver: Driver<K>,
    reply: Zeroizing<[u8; 1514]>,
    len: usize,
    complete: bool,
    _runtime: Runtime,
}

impl<K: KeyStore> Wpa<K> {
    /// Start a new station only for the provisioned network. No fallback
    /// to test credentials on absence, mismatch or storage error.
    pub fn from_profile(
        mac: [u8; 6],
        ap: [u8; 6],
        ssid: &[u8],
        profile: &credentials::Network<impl pi4_radio::storage::Slot<{ credentials::RECORD_LEN }>>,
        rsne: &[u8],
        keys: K,
    ) -> Result<Self, Error> {
        let pmk = profile.unlock(ssid, ap)?;
        Self::configure(Runtime::acquire()?, mac, ap, pmk, rsne, keys)
    }

    pub fn new(
        mac: [u8; 6],
        ap: [u8; 6],
        ssid: &[u8],
        pass: &[u8],
        rsne: &[u8],
        keys: K,
    ) -> Result<Self, Error> {
        Self::configure(
            Runtime::acquire()?,
            mac,
            ap,
            derive(ssid, pass)?,
            rsne,
            keys,
        )
    }
    fn configure(
        runtime: Runtime,
        mac: [u8; 6],
        ap: [u8; 6],
        pmk: Zeroizing<[u8; 32]>,
        rsne: &[u8],
        keys: K,
    ) -> Result<Self, Error> {
        if mac == ap
            || [mac, ap].iter().any(|a| a[0] & 1 != 0 || *a == [0; 6])
            || !(2..=257).contains(&rsne.len())
            || rsne[0] != 48
            || usize::from(rsne[1]) + 2 != rsne.len()
        {
            return Err(Error::Protocol);
        }
        let mut beacon = [0; 257];
        beacon[..rsne.len()].copy_from_slice(rsne);
        Ok(Self {
            mac,
            ap,
            pmk,
            rsne: beacon,
            rsne_len: rsne.len(),
            ie: [0; 257],
            ie_len: 0,
            sm: ptr::null_mut(),
            driver: Driver { keys, peer: None },
            reply: Zeroizing::new([0; 1514]),
            len: 0,
            complete: false,
            _runtime: runtime,
        })
    }
    pub fn association_ie(&self) -> &[u8] {
        &self.ie[..self.ie_len]
    }
}

impl<K: KeyStore> Supplicant for Wpa<K> {
    fn associate(&mut self, peer: Association) -> Result<(), Error> {
        self.revoke();
        if peer.bssid != self.ap {
            return Err(Error::Protocol);
        }
        let mut n = self.ie.len();
        // SAFETY: donor copies addresses, PMK and RSNE and bounds the IE by n.
        self.sm = unsafe {
            raven_wpa_new(
                self.mac.as_ptr(),
                self.ap.as_ptr(),
                self.pmk.as_ptr(),
                self.rsne.as_ptr(),
                self.rsne_len,
                self.ie.as_mut_ptr(),
                &mut n,
            )
        };
        if self.sm.is_null() {
            return Err(Error::Unsupported);
        }
        self.ie_len = n;
        self.driver.peer = Some(peer);
        Ok(())
    }
    fn poll(&mut self) -> Result<(), Error> {
        // SAFETY: this controller owns the event loop and current machine.
        if !self.sm.is_null()
            && unsafe { raven_wpa_timers() != 0 || raven_wpa_failed(self.sm) != 0 }
        {
            return Err(Error::Timeout);
        }
        Ok(())
    }
    fn eapol(&mut self, peer: Association, frame: &[u8]) -> Result<Decision, Error> {
        if self.driver.peer != Some(peer)
            || self.len != 0
            || !(18..=1514).contains(&frame.len())
            || frame[..6] != self.mac
            || frame[6..12] != self.ap
            || frame[12..14] != [0x88, 0x8e]
            || frame[15] != 3
        {
            return Err(Error::Protocol);
        }
        let mut complete = 0;
        self.poll()?;
        // SAFETY: current peer implies a live machine. The C glue limits the
        // reply to 1514 bytes and retains no Rust pointers across the call.
        let n = unsafe {
            raven_wpa_rx(
                self.sm,
                frame[14..].as_ptr(),
                frame.len() - 14,
                self.reply.as_mut_ptr(),
                ptr::from_mut(&mut self.driver).cast(),
                install::<K>,
                &mut complete,
            )
        };
        if n < 0 {
            return Err(Error::Firmware);
        }
        self.len = n as usize;
        self.complete = complete != 0;
        Ok(Decision::Pending)
    }
    fn reply(&self) -> Option<(Association, &[u8])> {
        (self.len != 0).then_some((self.driver.peer?, &self.reply[..self.len]))
    }
    fn sent(&mut self) -> Result<Decision, Error> {
        if self.len == 0 {
            return Err(Error::Protocol);
        }
        self.poll()?;
        self.reply.zeroize();
        self.len = 0;
        Ok(if self.complete {
            // SAFETY: only the current machine can have a pending reply.
            unsafe { raven_wpa_sent(self.sm) };
            Decision::Installed(self.driver.peer.ok_or(Error::Protocol)?)
        } else {
            Decision::Pending
        })
    }
    fn revoke(&mut self) {
        if let Some(peer) = self.driver.peer.take() {
            self.driver.keys.clear(peer);
        }
        // SAFETY: the C destructor accepts null and owns the whole machine.
        unsafe { raven_wpa_free(core::mem::replace(&mut self.sm, ptr::null_mut())) };
        self.reply.zeroize();
        self.len = 0;
        self.ie_len = 0;
        self.complete = false;
    }
}
impl<K: KeyStore> Drop for Wpa<K> {
    fn drop(&mut self) {
        self.revoke()
    }
}

#[cfg(all(test, feature = "simulated-ap"))]
mod tests;

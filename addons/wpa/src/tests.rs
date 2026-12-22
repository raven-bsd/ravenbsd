// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use crate::credentials::{Network, RECORD_LEN};
use crate::simulation::{AP, MAC, PASS, SSID, Scenario, Wire};
use crate::{Error, derive};
use core::cell::Cell;
use pi4_radio::storage::{Error as StorageError, Slot};
use virtio_net::RING_REGION_LEN;
use zeroize::Zeroizing;

#[test]
fn provisioning_message_has_one_bounded_passphrase() {
    let d = Disk::default();
    for (length, trailing) in [(0, 0), (7, 0), (64, 0), (255, 0), (8, 1)] {
        let mut message = Zeroizing::new([0; 96]);
        message[..32].fill(7);
        message[32] = length;
        message[33..41].copy_from_slice(b"password");
        message[95] = trailing;
        assert!(Network::provision_message(&d, SSID, AP, message).is_err());
        assert!(d.data.get().is_none());
    }
    let mut message = Zeroizing::new([0; 96]);
    message[..32].fill(7);
    message[32] = 63;
    message[33..].fill(b'x');
    Network::provision_message(&d, SSID, AP, message).unwrap();
    assert!(*vault(&d, 7).unlock(SSID, AP).unwrap() == *derive(SSID, &[b'x'; 63]).unwrap());
}

#[derive(Default)]
struct Disk {
    data: Cell<Option<[u8; RECORD_LEN]>>,
    fault: Cell<Option<&'static str>>,
}
impl Slot<RECORD_LEN> for &Disk {
    fn read(&self) -> Result<Option<[u8; RECORD_LEN]>, StorageError> {
        if self.fault.get() == Some("read") {
            return Err(StorageError::Transport);
        }
        Ok(self.data.get())
    }
    fn insert(&mut self, data: &[u8; RECORD_LEN]) -> Result<(), StorageError> {
        if self.fault.get() == Some("write") || self.data.get().is_some() {
            return Err(StorageError::Transport);
        }
        if self.fault.get() != Some("lost") {
            self.data.set(Some(*data));
        }
        Ok(())
    }
    fn erase(&mut self) -> Result<(), StorageError> {
        if self.fault.get() != Some("erase") {
            self.data.set(None);
        }
        Ok(())
    }
}
fn vault(disk: &Disk, k: u8) -> Network<&Disk> {
    Network::new(disk, Zeroizing::new([k; 32]))
}

#[test]
fn protected_network_binds_exact_ssid_and_bssid_and_never_replaces() {
    let d = Disk::default();
    assert!(vault(&d, 7).unlock(SSID, AP).is_err());
    vault(&d, 7).provision(SSID, AP, PASS).unwrap();
    let saved = d.data.get().unwrap();
    let expected = derive(SSID, PASS).unwrap();
    for clear in [SSID, PASS, &AP, &expected[..], &[7; 32]] {
        assert!(!saved.windows(clear.len()).any(|s| s == clear));
    }
    for (name, ap, key) in [
        (b"RavenBSD-fixture\0".as_slice(), AP, 7),
        (SSID, [2; 6], 7),
        (SSID, AP, 8),
    ] {
        let mut denied = vault(&d, key);
        assert!(denied.unlock(name, ap).is_err());
        assert!(denied.forget(name, ap).is_err());
        assert!(denied.provision(name, ap, PASS).is_err());
    }
    assert!(vault(&d, 7).provision(SSID, AP, b"changed-pass").is_err());
    assert!(d.data.get() == Some(saved));
    assert!(*vault(&d, 7).unlock(SSID, AP).unwrap() == *expected);
    vault(&d, 7).forget(SSID, AP).unwrap();
    assert!(vault(&d, 7).unlock(SSID, AP).is_err());
    vault(&d, 7).provision(SSID, AP, PASS).unwrap();
    assert!(d.data.get() != Some(saved));
}

#[test]
fn invalid_provisioning_and_storage_faults_fail_closed() {
    let d = Disk::default();
    for (name, ap, pass) in [
        (SSID, [0; 6], PASS),
        (SSID, [1; 6], PASS),
        (b"", AP, PASS),
        (&[0; 33], AP, PASS),
        (SSID, AP, b"short"),
        (SSID, AP, b"bad\0password"),
        (SSID, AP, &[65; 64]),
    ] {
        assert!(vault(&d, 7).provision(name, ap, pass).is_err());
    }
    for fault in ["read", "write", "lost"] {
        d.fault.set(Some(fault));
        assert!(vault(&d, 7).provision(SSID, AP, PASS).is_err());
        assert!(d.data.get().is_none());
    }
    d.fault.set(None);
    vault(&d, 7).provision(SSID, AP, PASS).unwrap();
    let saved = d.data.get().unwrap();
    for index in [0, 24, RECORD_LEN - 1] {
        let mut damaged = saved;
        damaged[index] ^= 1;
        d.data.set(Some(damaged));
        assert!(vault(&d, 7).unlock(SSID, AP).is_err());
        assert!(vault(&d, 7).forget(SSID, AP).is_err());
        assert!(vault(&d, 7).provision(SSID, AP, PASS).is_err());
        assert!(d.data.get() == Some(damaged));
    }
    d.data.set(Some(saved));
    d.fault.set(Some("erase"));
    assert!(vault(&d, 7).forget(SSID, AP).is_err());
}

#[test]
fn hostapd_and_supplicant_control_the_hosted_port() {
    // Keep station construction in the same test as the simulated AP:
    // both use the single process-global donor event loop.
    struct Idle;
    impl crate::KeyStore for Idle {
        fn install(
            &mut self,
            _: crate::Association,
            _: u8,
            _: &[u8; 16],
            _: &[u8; 6],
        ) -> Result<(), Error> {
            panic!("installation before association")
        }
        fn clear(&mut self, _: crate::Association) {}
    }
    let d = Disk::default();
    let mut region = [0x55; RING_REGION_LEN];
    let mut wire = Wire::default();
    let rsne = [
        48, 20, 1, 0, 0, 15, 172, 4, 1, 0, 0, 15, 172, 4, 1, 0, 0, 15, 172, 2, 0, 0,
    ];
    let start = |ap, key| crate::Wpa::from_profile(MAC, ap, SSID, &vault(&d, key), &rsne, Idle);
    assert!(start(AP, 7).is_err());
    vault(&d, 7).provision(SSID, AP, PASS).unwrap();
    assert!(start([2; 6], 7).is_err());
    assert!(start(AP, 8).is_err());
    assert!(*start(AP, 7).unwrap().pmk == *derive(SSID, PASS).unwrap());
    assert!(wire.exercise_protected(&vault(&d, 8), &mut region).is_err());
    assert!(region.iter().all(|b| *b == 0x55));
    {
        let station = wire.exercise_protected(&vault(&d, 7), &mut region).unwrap();
        assert!(station.info().link);
        // DHCP must be able to start without any unsolicited AP traffic.
        assert_eq!(station.tx_credits(), 1);
    }
    vault(&d, 7).forget(SSID, AP).unwrap();
    vault(&d, 7).provision(SSID, AP, b"wrong-fixture").unwrap();
    assert!(wire.exercise_protected(&vault(&d, 7), &mut region).is_err());
    for case in [
        Scenario::WrongPassphrase,
        Scenario::RejectPairwise,
        Scenario::RejectGroup,
        Scenario::RekeyFailure,
        Scenario::RekeyTimeout,
        Scenario::Reconnect,
    ] {
        let mut region = [0; RING_REGION_LEN];
        let station = Wire::default()
            .exercise(case, &mut region)
            .unwrap_or_else(|e| panic!("{case:?}: {e:?}"));
        assert_eq!(station.info().link, matches!(case, Scenario::Reconnect));
        if case != Scenario::Reconnect {
            assert!(station.supplicant().association_ie().is_empty());
        }
    }
}

#[test]
fn missing_or_truncated_credentials_never_start_a_handshake() {
    for (ssid, pass) in [
        (b"".as_slice(), b"station1".as_slice()),
        (b"fixture", b""),
        (b"fixture", b"short"),
        (b"fixture", b"station1\0more"),
        (&[1; 33], b"station1"),
        (b"fixture", &[65; 64]),
    ] {
        assert!(matches!(derive(ssid, pass), Err(Error::Range)));
    }
}

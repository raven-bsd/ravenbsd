// SPDX-License-Identifier: BSD-3-Clause
use crate::simulation::{Scenario, Wire};
use crate::{Error, derive};
use virtio_net::RING_REGION_LEN;

#[test]
fn hostapd_and_supplicant_control_the_hosted_port() {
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

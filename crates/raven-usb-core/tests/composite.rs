// SPDX-License-Identifier: BSD-3-Clause
use raven_usb_core::{Configuration, claims::Claims};

#[test]
fn concurrent_claims_and_replug() {
    let bytes = include_bytes!("../../raven-usb-audio/tests/data/m0.usb");
    let config = Configuration::parse(&bytes[18..]).unwrap();
    let mut bus = Claims::default();
    assert!(bus.attach(1, config.clone()));
    assert!(bus.attach(2, config.clone()));
    let first = bus.claim(1, 1).unwrap();
    let mic = bus.claim(1, 2).unwrap();
    let hid = bus.claim(1, 3).unwrap();
    let other = bus.claim(2, 1).unwrap();
    assert!(bus.claim(1, 1).is_none());
    assert_eq!(
        bus.interface(&first, 1).unwrap().endpoints[0]
            .address
            .to_byte(),
        2
    );
    assert_eq!(
        bus.interface(&mic, 1).unwrap().endpoints[0]
            .address
            .to_byte(),
        0x82
    );
    assert_eq!(bus.interface(&hid, 0).unwrap().descriptor.class, 3);
    assert!(bus.interface(&hid, 1).is_none());
    bus.detach(1);
    assert!(bus.attach(1, config));
    let new = bus.claim(1, 1).unwrap();
    bus.release(first);
    assert!(bus.interface(&new, 1).is_some());
    assert!(bus.interface(&mic, 1).is_none());
    assert!(bus.interface(&other, 1).is_some());
}

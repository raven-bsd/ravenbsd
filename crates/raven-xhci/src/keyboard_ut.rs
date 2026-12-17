// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn hub_descriptor_bounds_and_tt_think_time_are_checked() {
    assert_eq!(
        HubDescriptor::parse(&[9, 0x29, 3, 0x60, 0, 50, 0]).unwrap(),
        HubDescriptor {
            ports: 3,
            tt_think: 3,
            power_good: 50
        }
    );
    for bytes in [
        &[9, 0x29, 0, 0, 0, 0, 0][..],
        &[9, 0x29, 16, 0, 0, 0, 0],
        &[9, 0x2a, 3, 0, 0, 0, 0],
        &[9, 0x29, 3],
    ] {
        assert!(HubDescriptor::parse(bytes).is_err());
    }
}

#[test]
fn composite_keyboard_binding_uses_interface_and_endpoint_not_the_first_hid() {
    let bytes = [
        9, 2, 59, 0, 2, 1, 0, 0x80, 50,
        // First HID is consumer control, not a boot keyboard.
        9, 4, 0, 0, 1, 3, 0, 0, 0, 9, 0x21, 0x11, 1, 0, 1, 0x22, 32, 0, 7, 5, 0x81, 3, 8, 0, 10,
        // Boot keyboard lives on interface 2 / endpoint 3 IN.
        9, 4, 2, 0, 1, 3, 1, 1, 0, 9, 0x21, 0x11, 1, 0, 1, 0x22, 63, 0, 7, 5, 0x83, 3, 8, 0, 10,
    ];
    let configuration = Configuration::parse(&bytes).unwrap();
    assert_eq!(
        select_boot_keyboard(&configuration),
        Some((2, (0x83, 8, 10), 63))
    );
    let mut mouse = bytes;
    mouse[41] = 2;
    assert_eq!(
        select_boot_keyboard(&Configuration::parse(&mouse).unwrap()),
        None
    );
}

#[test]
fn hid_class_requests_target_the_selected_interface() {
    let device =
        DeviceDescriptor::parse(&[18, 1, 0, 2, 0, 0, 0, 8, 0xac, 5, 0x20, 2, 0, 1, 0, 0, 0, 1])
            .unwrap();
    let binding = KeyboardBinding {
        slot: 2,
        root_port: 1,
        hub_slot: 1,
        hub_port: 2,
        device,
        interfaces: 2,
        interface: 2,
        endpoint: 0x83,
        report_length: 63,
        max_packet: 8,
        interval: 10,
    };
    for setup in [
        raven_usb_hid::SetupPacket::set_protocol(0),
        raven_usb_hid::SetupPacket::set_idle(0, 0),
        raven_usb_hid::SetupPacket::set_report(2, 0, 1),
        raven_usb_hid::SetupPacket::get_descriptor(0x22, 0, 63),
    ] {
        assert_eq!(binding.hid_setup(setup).index, 2);
    }
}

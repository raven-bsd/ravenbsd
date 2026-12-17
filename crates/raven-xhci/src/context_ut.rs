// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Assertions for the xHCI input-context encoding.

use super::*;
use crate::error::XhciError;

#[test]
fn downstream_context_keeps_root_port_route_and_high_speed_tt() {
    let hub = SlotTopology {
        root_port: 1,
        speed: 3,
        hub_ports: 3,
        tt_think: 2,
        ..SlotTopology::default()
    };
    for stride in [32, 64] {
        let child = hub.child(7, 2, 1).unwrap();
        let mut bytes = [0; MAX_INPUT_CONTEXT];
        encode_address_input(stride, 1, 1, 0x4_0611_a000, 8, &mut bytes).unwrap();
        encode_topology(stride, child, &mut bytes).unwrap();
        assert_eq!(u32_at(&bytes, stride), (1 << 27) | (1 << 20) | 2);
        assert_eq!(u32_at(&bytes, stride + 4), 1 << 16);
        assert_eq!(u32_at(&bytes, stride + 8), 7 | (2 << 8));
        let hs_child = hub.child(7, 1, 3).unwrap();
        assert_eq!((hs_child.tt_slot, hs_child.tt_port), (0, 0));
        assert!(
            child.child(8, 1, 2).is_err(),
            "a non-hub cannot have children"
        );
    }
    assert!(hub.child(7, 4, 1).is_err());
}

#[test]
fn nested_high_speed_hubs_select_the_nearest_translator_and_append_route_nibbles() {
    let via = SlotTopology {
        root_port: 1,
        speed: 3,
        hub_ports: 4,
        ..SlotTopology::default()
    };
    let apple = SlotTopology {
        hub_ports: 3,
        ..via.child(1, 3, 3).unwrap()
    };
    assert_eq!((apple.route, apple.tt_slot, apple.tt_port), (3, 0, 0));
    let keyboard = apple.child(2, 2, 1).unwrap();
    assert_eq!(
        (
            keyboard.root_port,
            keyboard.route,
            keyboard.tt_slot,
            keyboard.tt_port
        ),
        (1, 0x23, 2, 2)
    );
    for stride in [32, 64] {
        let mut bytes = [0; MAX_INPUT_CONTEXT];
        encode_address_input(stride, 1, 1, 0x4_0611_a000, 8, &mut bytes).unwrap();
        encode_topology(stride, keyboard, &mut bytes).unwrap();
        assert_eq!(u32_at(&bytes, stride), (1 << 27) | (1 << 20) | 0x23);
        assert_eq!(u32_at(&bytes, stride + 4), 1 << 16);
        assert_eq!(u32_at(&bytes, stride + 8), 2 | (2 << 8));
    }
}

#[test]
fn full_speed_hubs_preserve_the_high_speed_ancestors_tt_slot_and_port() {
    let root = SlotTopology {
        root_port: 1,
        speed: 3,
        hub_ports: 4,
        multi_tt: true,
        ..SlotTopology::default()
    };
    let fs_hub = SlotTopology {
        hub_ports: 3,
        ..root.child(7, 3, 1).unwrap()
    };
    let keyboard = fs_hub.child(8, 2, 2).unwrap();
    assert_eq!(
        (
            keyboard.route,
            keyboard.tt_slot,
            keyboard.tt_port,
            keyboard.multi_tt
        ),
        (0x23, 7, 3, true)
    );
    assert!(
        fs_hub.child(8, 1, 3).is_err(),
        "FS hub cannot provide a high-speed child"
    );
}

#[test]
fn routing_stops_at_five_nibbles_and_rejects_malformed_paths() {
    let mut hub = SlotTopology {
        root_port: 1,
        speed: 3,
        hub_ports: 15,
        ..SlotTopology::default()
    };
    for port in 1..=5 {
        hub = SlotTopology {
            hub_ports: 15,
            ..hub.child(port, port, 3).unwrap()
        };
        assert_eq!(hub.depth().unwrap(), usize::from(port));
    }
    assert_eq!(hub.route, 0x54321);
    assert!(hub.child(6, 1, 3).is_err());
    for route in [0x10, 0x103, 0x100000] {
        assert!(SlotTopology { route, ..hub }.depth().is_err());
    }
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    let mut word = [0u8; 4];
    word.copy_from_slice(&bytes[offset..offset + 4]);
    u32::from_le_bytes(word)
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    let mut word = [0u8; 8];
    word.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_le_bytes(word)
}

#[test]
fn the_context_sizes_follow_csz() {
    assert_eq!(context_size(false), 32);
    assert_eq!(context_size(true), 64);
    assert_eq!(input_context_size(32), 32 + 32 * 32);
    assert_eq!(input_context_size(64), MAX_INPUT_CONTEXT);
}

#[test]
fn address_device_encodes_slot_and_ep0() {
    let mut bytes = [0u8; MAX_INPUT_CONTEXT];
    encode_address_input(64, 2, 3, 0x8000, 8, &mut bytes).expect("address");
    assert_eq!(u32_at(&bytes, 4), 0x3);
    assert_eq!(u32_at(&bytes, 32), 0, "input control padding");
    assert_eq!(u32_at(&bytes, 64), (1 << 27) | (3 << 20));
    assert_eq!(u32_at(&bytes, 68), 2 << 16);
    let ep0 = 2 * 64;
    assert_eq!(u32_at(&bytes, ep0 + 4), (3 << 1) | (4 << 3) | (8 << 16));
    assert_eq!(u64_at(&bytes, ep0 + 8), 0x8001);
    assert_eq!(u32_at(&bytes, ep0 + 16), 8);
}

#[test]
fn configure_endpoint_encodes_ep1_and_keeps_ep0() {
    let mut bytes = [0u8; MAX_INPUT_CONTEXT];
    encode_configure_input(64, 1, 1, 0x8000, 0x9000, 8, 10, &mut bytes).expect("configure");
    assert_eq!(u32_at(&bytes, 4), 0x9);
    assert_eq!(u32_at(&bytes, 64), (3 << 27) | (1 << 20));
    assert_eq!(u64_at(&bytes, 2 * 64 + 8), 0x8001);
    let ep1 = 4 * 64;
    assert_eq!(u32_at(&bytes, ep1), 6 << 16, "10 ms -> 64 microframes");
    assert_eq!(u32_at(&bytes, ep1 + 4), (3 << 1) | (7 << 3) | (8 << 16));
    assert_eq!(u64_at(&bytes, ep1 + 8), 0x9001);
    assert_eq!(u32_at(&bytes, ep1 + 16), (8 << 16) | 8);
}

#[test]
fn thirty_two_byte_contexts_keep_high_dma_bits_and_convert_hs_interval() {
    let mut bytes = [0; MAX_INPUT_CONTEXT];
    encode_address_input(32, 1, 2, 0x4_0610_c000, 8, &mut bytes).unwrap();
    assert_eq!(u32_at(&bytes, 32), (1 << 27) | (2 << 20));
    assert_eq!(u64_at(&bytes, 64 + 8), 0x4_0610_c001);
    encode_configure_input(32, 1, 3, 0x4_0610_c000, 0x4_0610_d000, 8, 4, &mut bytes).unwrap();
    assert_eq!(u32_at(&bytes, 128), 3 << 16);
    assert_eq!(u64_at(&bytes, 128 + 8), 0x4_0610_d001);
}

#[test]
fn invalid_context_sizes_and_short_buffers_are_rejected() {
    let mut bytes = [0u8; MAX_INPUT_CONTEXT];
    assert_eq!(
        encode_address_input(16, 1, 1, 0x8000, 8, &mut bytes),
        Err(XhciError::Length)
    );
    assert_eq!(
        encode_address_input(32, 1, 1, 0x8000, 8, &mut bytes[..64]),
        Err(XhciError::Length)
    );
    assert_eq!(
        encode_configure_input(32, 1, 1, 0x8000, 0x9000, 8, 10, &mut []),
        Err(XhciError::Length)
    );
}

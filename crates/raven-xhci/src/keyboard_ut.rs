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
        path: HubPath::default().child(1, 2).unwrap(),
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

fn hub_node(slot: u8, path: HubPath) -> HubNode {
    HubNode {
        slot,
        address: slot,
        path,
        seen: 0,
        topology: SlotTopology {
            root_port: 1,
            speed: 3,
            hub_ports: 4,
            ..SlotTopology::default()
        },
    }
}

#[test]
fn retry_targets_only_the_failed_leaf_below_a_shared_hub() {
    let parent = HubPath::default().child(1, 2).unwrap();
    let keyboard = parent.child(2, 3).unwrap();
    let audio = parent.child(2, 4).unwrap();
    let mut bus = Bus {
        root_port: 1,
        retry: None,
        pool: AddressPool::new(),
        tree: HubTree::new(hub_node(1, HubPath::default())),
        leaves: alloc::vec![
            Attachment {
                slot: 3,
                path: keyboard,
                device: Enumerator::new(),
                keyboard: None
            },
            Attachment {
                slot: 4,
                path: audio,
                device: Enumerator::new(),
                keyboard: None
            },
        ],
    };
    assert!(!bus.retry_leaf(99));
    assert!(bus.retry_leaf(3));
    let link = bus.retry.unwrap();
    assert!(keyboard.contains(link));
    assert!(!audio.contains(link));
    assert!(!parent.contains(link));
}

#[test]
fn detached_hub_subtree_is_removed_deepest_first_despite_reused_indices() {
    let mut tree = HubTree::new(hub_node(1, HubPath::default()));
    let apple = HubPath::default().child(1, 3).unwrap();
    // Simulate a low free index reused by a grandchild after its parent was installed.
    tree.nodes[1] = Some(hub_node(3, apple.child(2, 2).unwrap()));
    tree.nodes[4] = Some(hub_node(2, apple));
    tree.nodes[2] = Some(hub_node(4, HubPath::default().child(1, 1).unwrap()));
    let mut removed = alloc::vec::Vec::new();
    let mut pool = AddressPool::new();
    for address in 1..=4 {
        assert_eq!(pool.assign().unwrap(), address);
    }
    tree.remove_branch(HubLink { slot: 1, port: 3 }, |node| {
        removed.push((node.slot, node.address));
        pool.release(node.address).unwrap();
        Ok(())
    })
    .unwrap();
    assert_eq!(removed, [(3, 3), (2, 2)]);
    assert!(tree.nodes[1].is_none() && tree.nodes[4].is_none());
    assert_eq!(tree.nodes[0].unwrap().slot, 1);
    assert_eq!(tree.nodes[2].unwrap().slot, 4, "unrelated hub must survive");
    assert!(pool.is_assigned(1) && pool.is_assigned(4));
    assert!(!pool.is_assigned(2) && !pool.is_assigned(3));
    tree.insert(hub_node(5, apple)).unwrap();
    assert_eq!(tree.nodes[1].unwrap().slot, 5, "reuse only removed entries");
}

#[test]
fn failed_hardware_detach_does_not_release_or_reuse_live_state() {
    let mut tree = HubTree::new(hub_node(1, HubPath::default()));
    tree.insert(hub_node(2, HubPath::default().child(1, 3).unwrap()))
        .unwrap();
    assert!(
        tree.remove_branch(HubLink { slot: 1, port: 3 }, |_| Err(
            "disable failed".into()
        ))
        .is_err()
    );
    assert_eq!(tree.nodes[1].unwrap().slot, 2);
}

#[test]
fn ancestor_connection_is_checked_before_querying_descendants() {
    let path = HubPath::default().child(1, 3).unwrap().child(2, 2).unwrap();
    let mut queried = alloc::vec::Vec::new();
    let connected = path
        .connected(|link| {
            queried.push(link.slot);
            assert_eq!(link.slot, 1, "must not query removed Apple hub");
            Ok(0)
        })
        .unwrap();
    assert!(!connected);
    assert_eq!(queried, [1]);
    queried.clear();
    assert!(
        path.connected(|link| {
            queried.push(link.slot);
            Ok(3)
        })
        .unwrap()
    );
    assert_eq!(queried, [1, 2]);
    assert!(
        !path.connected(|_| Ok(3 | (1 << 16))).unwrap(),
        "reattach invalidates slot identity"
    );
}

#[test]
fn hub_depth_and_total_device_capacity_are_bounded() {
    let mut path = HubPath::default();
    for slot in 1..=5 {
        path = path.child(slot, 1).unwrap();
    }
    assert!(path.child(6, 1).is_err());
    let mut tree = HubTree::new(hub_node(1, HubPath::default()));
    assert!(
        tree.insert(hub_node(2, path)).is_err(),
        "no route room below a depth-five hub"
    );
    for slot in 2..=MAX_HUBS as u8 {
        tree.insert(hub_node(slot, HubPath::default().child(1, slot).unwrap()))
            .unwrap();
    }
    assert!(
        tree.insert(hub_node(8, HubPath::default().child(1, 8).unwrap()))
            .is_err()
    );
}

// SPDX-License-Identifier: BSD-3-Clause
use super::*;

#[test]
fn empty_regular_file_has_no_signature() {
    let f = tempfile::tempfile().unwrap();
    f.set_len(8 * 1024 * 1024).unwrap();
    assert_eq!(signature(&f, 0, 16384).unwrap(), "");
}

fn card() -> Card {
    Card {
        name: "mmcblk1".into(),
        dev: "179:8".into(),
        capacity: 16 << 30,
        seq: 22,
        path: "/sys/devices/platform/mmc_host/mmc1/mmc1:aaaa/block/mmcblk1".into(),
        vendor: "0x11".into(),
        model: "SD".into(),
        serial: "0x987".into(),
        medium: Medium::Sd("a".repeat(32)),
        removable: true,
        read_only: false,
        children: vec![Node {
            dev: "179:9".into(),
            start: 2048,
            len: 8192,
            signature: "vfat".into(),
            ..Node::default()
        }],
        ..Card::default()
    }
}

#[test]
fn identified_sd_is_eligible_but_ambiguous_reader_is_not() {
    let mut c = card();
    assert!(eligible(&c, &BTreeSet::new()).is_ok());
    c.medium = Medium::Unknown;
    assert!(eligible(&c, &BTreeSet::new()).is_err());
    c.medium = Medium::UsbSd;
    c.path = "/sys/devices/pci0000:00/usb1/1-3/host2/target2:0:0/2:0:0:0/block/sdb".into();
    c.name = "sdb".into();
    assert!(eligible(&c, &BTreeSet::new()).is_ok());
    c.serial.clear();
    assert!(eligible(&c, &BTreeSet::new()).is_err());
}

#[test]
fn refuse_critical_mount_swap_and_stacked_descendants() {
    for id in ["179:8", "179:9"] {
        assert!(eligible(&card(), &BTreeSet::from([id.into()])).is_err());
    }
    for sig in [
        "LVM2_member",
        "linux_raid_member",
        "mpath_member",
        "swap",
        "crypto_LUKS",
        "zfs_member",
    ] {
        let mut c = card();
        c.children[0].signature = sig.into();
        assert!(eligible(&c, &BTreeSet::new()).is_err(), "{sig}");
    }
    for depth in 0..3 {
        let mut c = card();
        let mut n = &mut c.children[0];
        for _ in 0..depth {
            n.children.push(Node {
                dev: "253:1".into(),
                ..Node::default()
            });
            n = &mut n.children[0];
        }
        n.busy = true;
        assert!(eligible(&c, &BTreeSet::new()).is_err());
    }
}

#[test]
fn reject_internal_virtual_nas_san_and_development_storage() {
    for path in [
        "virtual/block/loop0",
        "virtual/block/dm-0",
        "pci/nvme",
        "pci/ata1",
        "platform/host/sas",
        "pci/iscsi/session4",
        "fc_host",
        "nvme-fabrics",
        "virtio",
        "virtual/block/nbd0",
        "virtual/block/md0",
        "pci/usb1/external-ssd",
    ] {
        let mut c = card();
        c.path = format!("/sys/devices/{path}");
        assert!(eligible(&c, &BTreeSet::new()).is_err(), "{path}");
    }
    let mut c = card();
    c.medium = Medium::Unknown;
    c.path = "/sys/devices/pci/usb1/block/sda".into();
    assert!(eligible(&c, &BTreeSet::new()).is_err());
}

#[test]
fn identity_change_or_removal_invalidates_confirmation() {
    let selected = card();
    let mut replacement = selected.clone();
    replacement.seq += 1;
    assert!(same(&selected, Some(&replacement)).is_err());
    replacement = selected.clone();
    replacement.serial.push('2');
    assert!(same(&selected, Some(&replacement)).is_err());
    assert!(same(&selected, None).is_err());
}

// SPDX-License-Identifier: BSD-3-Clause
use super::*;

#[test]
fn protected_parents_include_recursive_backing_storage() {
    let mut ids = BTreeSet::new();
    protect("253:0", &mut ids, &|id| {
        Ok(match id {
            "253:0" => vec!["9:0".into()],
            "9:0" => vec!["179:9".into(), "8:1".into()],
            _ => vec![],
        })
    })
    .unwrap();
    assert!(eligible(&card(), &ids).is_err());
    assert!(protect("8:99", &mut ids, &|_| bail!("missing sysfs")).is_err());
}

#[test]
fn reject_ambiguous_usb_storage_even_with_sd_udev_label() {
    let known = "E:ID_BUS=usb\nE:ID_DRIVE_FLASH_SD=1\nE:ID_SERIAL_SHORT=12345";
    assert!(reader(known, "0bda", "0129", "12345").is_ok());
    assert!(reader(known, "ffff", "0000", "12345").is_err());
    assert!(reader(known, "0bda", "0129", "12346").is_err());
    for extra in ["E:ID_ATA=1", "E:ID_DRIVE_EXTERNAL=1", "E:ID_DRIVE_THUMB=1"] {
        assert!(reader(&format!("{known}\n{extra}"), "0bda", "0129", "12345").is_err());
    }
}

#[test]
fn compare_kernel_partitions_with_regular_file_and_reject_efi() {
    use std::os::unix::fs::FileExt;
    let file = tempfile::tempfile().unwrap();
    file.set_len(16 << 20).unwrap();
    let mut sector = [0u8; 512];
    sector[510..].copy_from_slice(&[0x55, 0xaa]);
    sector[450] = 0x0c;
    sector[454..458].copy_from_slice(&2048u32.to_le_bytes());
    sector[458..462].copy_from_slice(&8192u32.to_le_bytes());
    file.write_all_at(&sector, 0).unwrap();
    assert!(partitions(&file, &[]).is_err());
    assert!(partitions(&file, &card().children).is_ok());
    sector[446] = 0x80;
    file.write_all_at(&sector, 0).unwrap();
    assert!(
        partitions(&file, &card().children).is_err(),
        "active boot partition"
    );
    sector[446] = 0;
    sector[450] = 0xef;
    file.write_all_at(&sector, 0).unwrap();
    assert!(partitions(&file, &card().children).is_err());
}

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

#[test]
fn refuse_ambiguous_reader_identity() {
    let first = card();
    let mut other = first.clone();
    other.name = "mmcblk2".into();
    other.seq += 1;
    assert!(unique(&[first.clone(), other]).is_err());
    assert!(unique(&[first]).is_ok());
}

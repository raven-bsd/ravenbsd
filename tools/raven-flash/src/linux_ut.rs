// SPDX-License-Identifier: BSD-3-Clause
use super::*;

#[test]
fn exact_path_is_the_only_confirmation() {
    let mut second = card();
    second.name = "sdc".into();
    let cards = [card(), second];
    assert_eq!(destination("/dev/sdc\n", &cards).unwrap(), Some(&cards[1]));
    assert_eq!(
        destination("/dev/mmcblk1\n", &cards).unwrap(),
        Some(&cards[0])
    );
    for cancel in ["", "\n"] {
        assert_eq!(destination(cancel, &cards).unwrap(), None);
    }
    for bad in [
        "1\n",
        "yes\n",
        "sdc\n",
        "/dev/sdc",
        "/dev/sdc \n",
        " /dev/sdc\n",
        "/dev/sdc1\n",
        "/dev/sda\n",
        "/dev/../dev/sdc\n",
        "ERASE /dev/sdc\n",
    ] {
        assert!(destination(bad, &cards).is_err(), "{bad:?}");
    }
    assert!(destination("/dev/sdc\n", &[]).is_err());
    assert!(destination("/dev/mmcblk1\n", &[card(), card()]).is_err());
}

#[test]
fn compact_summary_only_shows_path_model_and_decimal_capacity() {
    let mut c = card();
    c.name = "sdc".into();
    c.vendor = "Generic".into();
    c.model = "MassStorageClass".into();
    c.capacity = 15_962_472_448;
    assert_eq!(
        c.summary(),
        "/dev/sdc  Generic Mass Storage Class  15.96 GB"
    );
    c.model = "SD_Reader\n".into();
    c.capacity = 512_000_000;
    assert_eq!(c.summary(), "/dev/sdc  Generic SD Reader  512.00 MB");
}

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

const PARENT: &str = "E:ID_BUS=usb\nE:ID_SERIAL_SHORT=000000001209\nE:ID_VENDOR_ID=05e3\nE:ID_MODEL_ID=0748\nE:ID_MODEL_FROM_DATABASE=All-in-One Cardreader";
const DISK: &str = "E:ID_BUS=usb\nE:ID_SERIAL_SHORT=000000001209\nE:ID_VENDOR_ID=05e3\nE:ID_MODEL_ID=0748\nE:ID_TYPE=disk\nE:ID_USB_DRIVER=usb-storage\nE:ID_USB_INTERFACES=:080650:\nE:ID_INSTANCE=0:1";

fn slots() -> Vec<Slot> {
    [0, 31176704, 0, 0]
        .into_iter()
        .enumerate()
        .map(|(lun, sectors)| Slot {
            lun: lun as u64,
            dev: format!("8:{}", (lun + 1) * 16),
            sectors,
            removable: true,
        })
        .collect()
}

#[test]
fn multi_slot_reader_uses_topology_and_media_not_usb_ids() {
    let mut group = slots();
    let check = |disk: &str, parent: &str, slots: &[Slot]| {
        reader(disk, parent, "000000001209", slots, "8:32")
    };
    check(DISK, PARENT, &group).unwrap();
    let no_db = PARENT.split("\nE:ID_MODEL_FROM_DATABASE=").next().unwrap();
    check(&format!("{DISK}\nE:ID_DRIVE_FLASH_SD=1"), no_db, &group).unwrap();
    check(
        DISK,
        &format!("{no_db}\nE:ID_MODEL=USB_Card_Reader"),
        &group,
    )
    .unwrap();
    assert!(check(DISK, no_db, &group).is_err());
    group[1].sectors = 456789;
    group[1].lun = 7;
    group.reverse();
    check(
        &DISK
            .replace("05e3", "abcd")
            .replace("0748", "9876")
            .replace("0:1", "0:7"),
        &PARENT.replace("05e3", "abcd").replace("0748", "9876"),
        &group,
    )
    .unwrap();
    assert!(check(DISK, PARENT, &group).is_err());
    assert!(reader(DISK, PARENT, "wrong", &slots(), "8:32").is_err());
    assert!(reader(DISK, PARENT, "000000001209", &slots(), "8:16").is_err());
}

#[test]
fn reject_ambiguous_usb_storage_even_with_sd_udev_label() {
    let check = |disk: &str, parent: &str, slots: &[Slot]| {
        reader(disk, parent, "000000001209", slots, "8:32")
    };
    let sd = format!("{DISK}\nE:ID_DRIVE_FLASH_SD=1");
    let single = &slots()[1..2];
    check(&sd, PARENT, single).unwrap();
    assert!(check(DISK, PARENT, single).is_err());
    assert!(check(DISK, &PARENT.replace("Cardreader", "Enclosure"), &slots()).is_err());
    assert!(
        check(
            &sd,
            &PARENT.replace("All-in-One Cardreader", "S101 4TB SSD"),
            single
        )
        .is_err()
    );
    for extra in [
        "E:ID_ATA=1",
        "E:ID_DRIVE_EXTERNAL=1",
        "E:ID_DRIVE_THUMB=1",
        "E:ID_DRIVE_FLASH_CF=1",
    ] {
        assert!(check(&format!("{sd}\n{extra}"), PARENT, single).is_err());
    }
    let mut both = slots();
    both[2].sectors = 1;
    assert!(check(DISK, PARENT, &both).is_err());
    let mut fixed = slots();
    fixed[0].removable = false;
    assert!(check(DISK, PARENT, &fixed).is_err());
    let mut duplicate = slots();
    duplicate[0].lun = 1;
    assert!(check(DISK, PARENT, &duplicate).is_err());
}

#[test]
fn compare_kernel_partitions_without_filtering_boot_flags_or_types() {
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
    assert!(partitions(&file, &card().children).is_ok());
    sector[446] = 0;
    sector[450] = 0xef;
    file.write_all_at(&sector, 0).unwrap();
    assert!(partitions(&file, &card().children).is_ok());
    sector[450] = 0x99;
    file.write_all_at(&sector, 0).unwrap();
    assert!(partitions(&file, &card().children).is_ok());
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
            name: "mmcblk1p1".into(),
            dev: "179:9".into(),
            start: 2048,
            len: 8192,
            signature: "vfat".into(),
            ..Node::default()
        }],
        ..Card::default()
    }
}

const HOST: &str = "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n";
const DESKTOP: &str = "2 1 179:9 / /media/bo/Raven\\040BSD rw shared:3 - ufs /dev/mmcblk1p1 rw\n";

fn mounted(extra: &str, busy: &[&str]) -> Result<Vec<Mount>> {
    let protected = busy.iter().map(|dev| dev.to_string()).collect();
    mount_plan(&card(), &format!("{HOST}{extra}"), protected, &|dev| {
        Ok(match dev {
            "179:9" => vec!["179:8".into()],
            "253:0" => vec!["179:9".into()],
            _ => vec![],
        })
    })
}

#[test]
fn desktop_mount_is_planned_only_for_the_identified_card() {
    let other = "3 1 8:17 / /media/bo/Other rw - vfat /dev/sdb1 rw\n";
    assert!(mounted(other, &[]).unwrap().is_empty());
    for base in ["/media", "/run/media"] {
        let line = DESKTOP.replace("/media", base);
        let plan = mounted(&format!("{line}{other}"), &[]).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].dev, "179:9");
        assert_eq!(plan[0].path, format!("{base}/bo/Raven BSD"));
    }
}

#[test]
fn protect_host_swap_layered_and_ambiguous_mounts() {
    for path in [
        "/",
        "/boot",
        "/boot/efi",
        "/efi",
        "/home",
        "/var",
        "/media",
        "/media-old/usb",
    ] {
        assert!(
            mounted(&DESKTOP.replace("/media/bo/Raven\\040BSD", path), &[]).is_err(),
            "{path}"
        );
    }
    for dev in ["179:8", "179:9"] {
        assert!(mounted(DESKTOP, &[dev]).is_err());
    }
    for line in [
        DESKTOP.replace(" / /media", " /subdir /media"),
        DESKTOP.replace("/dev/mmcblk1p1", "/dev/other"),
        DESKTOP.repeat(2),
        format!("{DESKTOP}3 1 253:0 / /home rw - ext4 /dev/dm-0 rw\n"),
        format!("{DESKTOP}3 2 0:44 / /media/bo/Raven\\040BSD/tmp rw - tmpfs tmpfs rw\n"),
        format!("{DESKTOP}3 1 8:17 / /media/bo/Raven\\040BSD rw - ext4 /dev/sdb1 rw\n"),
    ] {
        assert!(mounted(&line, &[]).is_err(), "{line}");
    }
}

#[test]
fn both_card_partitions_are_rechecked_before_each_unmount() {
    let mut selected = card();
    selected.children.push(Node {
        name: "mmcblk1p2".into(),
        dev: "179:10".into(),
        ..Node::default()
    });
    let second = "3 1 179:10 / /media/bo/ROOT rw - ufs /dev/mmcblk1p2 rw\n";
    selected.mounts = mount_plan(
        &selected,
        &format!("{HOST}{DESKTOP}{second}"),
        BTreeSet::new(),
        &|_| Ok(vec![]),
    )
    .unwrap();
    let mut after_first = selected.clone();
    after_first.mounts.pop();
    let mut snapshots = [selected.clone(), after_first].into_iter();
    let mut removed = Vec::new();
    let ready = selected
        .prepare(
            || snapshots.next().context("unexpected probe"),
            |mount| {
                removed.push(mount.dev.clone());
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(removed, ["179:10", "179:9"]);
    assert!(ready.mounts.is_empty());
}

#[test]
fn preparation_stops_on_replacement_remount_or_busy_filesystem() {
    let mut selected = card();
    selected.mounts = mounted(DESKTOP, &[]).unwrap();
    let mut changed = selected.clone();
    changed.seq += 1;
    assert!(
        selected
            .prepare(|| Ok(changed.clone()), |_| panic!("replacement"))
            .is_err()
    );
    changed = selected.clone();
    changed.mounts[0].id += 1;
    assert!(
        selected
            .prepare(|| Ok(changed.clone()), |_| panic!("remount"))
            .is_err()
    );
    assert!(
        selected
            .prepare(|| Ok(selected.clone()), |_| bail!("busy"))
            .is_err()
    );
    let mut unmounted = Vec::new();
    let ready = selected
        .prepare(
            || Ok(selected.clone()),
            |mount| {
                unmounted.push(mount.clone());
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(unmounted, selected.mounts);
    assert!(ready.mounts.is_empty());
    assert!(same(&ready, Some(&selected)).is_err());
    ready
        .prepare(|| panic!("no mounts"), |_| panic!("no unmount"))
        .unwrap();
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
        "unrecognized",
    ] {
        let mut c = card();
        c.children[0].signature = sig.into();
        assert!(eligible(&c, &BTreeSet::new()).is_ok(), "{sig}");
        c.children[0].busy = true;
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

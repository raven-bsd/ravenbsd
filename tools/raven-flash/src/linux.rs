// SPDX-License-Identifier: BSD-3-Clause
//! Linux sysfs topology, udev card classification and pinned block handles.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Medium {
    Sd(String),
    UsbSd,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Slot {
    lun: u64,
    dev: String,
    sectors: u64,
    removable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Node {
    name: String,
    dev: String,
    start: u64,
    len: u64,
    signature: String,
    busy: bool,
    children: Vec<Node>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Card {
    pub name: String,
    dev: String,
    pub capacity: u64,
    pub seq: u64,
    path: String,
    vendor: String,
    model: String,
    pub serial: String,
    medium: Medium,
    slots: Vec<Slot>,
    usb_id: String,
    removable: bool,
    read_only: bool,
    whole: Node,
    table: String,
    children: Vec<Node>,
}

fn unused(node: &Node, active: &BTreeSet<String>) -> Result<()> {
    ensure!(
        !node.busy && !active.contains(&node.dev),
        "{} mounted, swap, or layered storage",
        node.dev
    );
    ensure!(
        matches!(
            node.signature.as_str(),
            "" | "vfat" | "exfat" | "ntfs" | "ext2" | "ext3" | "ext4" | "ufs" | "iso9660"
        ),
        "unsupported or protected signature {:?}",
        node.signature
    );
    for child in &node.children {
        unused(child, active)?;
    }
    Ok(())
}

fn eligible(card: &Card, active: &BTreeSet<String>) -> Result<()> {
    let path = &card.path;
    ensure!(
        path.starts_with("/sys/devices/")
            && ![
                "virtual/", "iscsi", "session", "fc_host", "nvme", "/ata", "/sas", "virtio",
                "/vmbus", "/xen", "/rport-"
            ]
            .iter()
            .any(|tag| path.contains(tag)),
        "non-local or virtual topology"
    );
    ensure!(
        card.removable && !card.read_only && card.capacity > 0 && card.seq > 0,
        "not writable removable media"
    );
    ensure!(
        !card.vendor.is_empty()
            && !card.model.is_empty()
            && !card.serial.is_empty()
            && card
                .serial
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            && !card
                .serial
                .trim_start_matches("0x")
                .chars()
                .all(|c| c == '0'),
        "incomplete device identity"
    );
    match &card.medium {
        Medium::Sd(cid)
            if path.contains("/mmc_host/")
                && cid.len() == 32
                && cid.bytes().all(|b| b.is_ascii_hexdigit())
                && cid != &"0".repeat(32) => {}
        Medium::UsbSd
            if path.contains("/usb") && path.contains("/host") && path.contains("/target") => {}
        _ => bail!("no positive SD media or supported SD reader identity"),
    }
    ensure!(!active.contains(&card.dev), "whole device mounted or swap");
    unused(&card.whole, active)?;
    for part in &card.children {
        unused(part, active)?;
    }
    Ok(())
}

fn same(selected: &Card, current: Option<&Card>) -> Result<()> {
    ensure!(
        Some(selected) == current,
        "card removed or identity, capacity or topology changed"
    );
    Ok(())
}

fn attr(path: &Path, key: &str) -> Result<String> {
    Ok(fs::read_to_string(path.join(key))
        .with_context(|| format!("{}/{key}", path.display()))?
        .trim()
        .to_owned())
}

fn number(path: &Path, key: &str) -> Result<u64> {
    Ok(attr(path, key)?.parse()?)
}
fn devnum(n: u64) -> String {
    format!("{}:{}", libc::major(n), libc::minor(n))
}

fn protect(
    dev: &str,
    ids: &mut BTreeSet<String>,
    slaves: &impl Fn(&str) -> Result<Vec<String>>,
) -> Result<()> {
    if ids.insert(dev.to_owned()) {
        for backing in slaves(dev)? {
            protect(&backing, ids, slaves)?;
        }
    }
    Ok(())
}

fn backing(dev: &str) -> Result<Vec<String>> {
    let path = Path::new("/sys/dev/block").join(dev).canonicalize()?;
    if path.join("partition").try_exists()? {
        return Ok(vec![attr(
            path.parent().context("missing disk parent")?,
            "dev",
        )?]);
    }
    fs::read_dir(path.join("slaves"))?
        .map(|p| attr(&p?.path(), "dev"))
        .collect()
}

fn active() -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    let mut root = false;
    for line in fs::read_to_string("/proc/self/mountinfo")?.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        ensure!(fields.len() >= 10, "bad mount inventory");
        let critical = matches!(fields[4], "/" | "/boot" | "/boot/efi" | "/efi");
        root |= fields[4] == "/";
        if fields[2].starts_with("0:") {
            ensure!(
                !critical,
                "cannot establish host backing disk for {}",
                fields[4]
            );
        } else {
            protect(fields[2], &mut ids, &backing)?;
        }
    }
    ensure!(root, "missing host root mount");
    let swaps = fs::read_to_string("/proc/swaps")?;
    ensure!(swaps.starts_with("Filename"), "unresolved swap inventory");
    for line in swaps.lines().skip(1) {
        let path = line.split_whitespace().next().context("unknown swap")?;
        let meta = fs::metadata(path).context("unresolved swap")?;
        protect(
            &devnum(if meta.file_type().is_block_device() {
                meta.rdev()
            } else {
                meta.dev()
            }),
            &mut ids,
            &backing,
        )?;
    }
    Ok(ids)
}

fn udev(dev: &str) -> Result<String> {
    let db = format!("/run/udev/data/b{dev}");
    match fs::read_to_string(db) {
        Ok(s) => Ok(s),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}

fn node(path: &Path, partition: bool) -> Result<Node> {
    let dev = attr(path, "dev")?;
    let info = udev(&dev)?;
    let mut busy = fs::read_dir(path.join("holders"))?.next().is_some();
    if !partition {
        busy |= fs::read_dir(path.join("slaves"))?.next().is_some();
    }
    busy |= info.lines().any(|l| {
        l == "E:DM_MULTIPATH_DEVICE_PATH=1"
            || l.starts_with("E:MD_UUID=")
            || l.starts_with("E:DM_UUID=")
    });
    let signature = info
        .lines()
        .find_map(|l| l.strip_prefix("E:ID_FS_TYPE="))
        .unwrap_or_default()
        .into();
    Ok(Node {
        name: path
            .file_name()
            .context("missing node name")?
            .to_string_lossy()
            .into_owned(),
        dev,
        start: if partition { number(path, "start")? } else { 0 },
        len: number(path, "size")?,
        busy,
        signature,
        children: vec![],
    })
}

fn property<'a>(info: &'a str, prefix: &str) -> Option<&'a str> {
    info.lines().find_map(|line| line.strip_prefix(prefix))
}

fn reader(info: &str, parent: &str, serial: &str, slots: &[Slot], dev: &str) -> Result<()> {
    let has = |value: &str| info.lines().any(|line| line == value);
    for db in [info, parent] {
        ensure!(
            property(db, "E:ID_BUS=") == Some("usb")
                && property(db, "E:ID_SERIAL_SHORT=") == Some(serial),
            "USB parent and disk identity disagree"
        );
        ensure!(
            !db.lines().any(|line| matches!(
                line,
                "E:ID_ATA=1"
                    | "E:ID_DRIVE_EXTERNAL=1"
                    | "E:ID_DRIVE_THUMB=1"
                    | "E:ID_DRIVE_FLASH_CF=1"
                    | "E:ID_DRIVE_FLASH_MS=1"
                    | "E:ID_DRIVE_FLASH_SM=1"
                    | "E:ID_DRIVE_FLASH_XD=1"
                    | "E:ID_CDROM=1"
            ) || line.starts_with("E:ID_NVME")),
            "conflicting USB storage classification"
        );
    }
    for key in ["E:ID_VENDOR_ID=", "E:ID_MODEL_ID="] {
        ensure!(
            property(info, key) == property(parent, key),
            "USB identifiers disagree"
        );
    }
    // The USB database is optional. Require two independent indications:
    // explicit SD classification, a reader descriptor, or multiple removable
    // LUNs on the same mass-storage target. Never accept a model by itself.
    let mut card_reader = false;
    for model in [parent, info].into_iter().flat_map(|db| {
        ["E:ID_MODEL_FROM_DATABASE=", "E:ID_MODEL="]
            .into_iter()
            .filter_map(move |key| property(db, key))
    }) {
        let model = model.to_ascii_lowercase().replace([' ', '-', '_'], "");
        ensure!(
            !["ssd", "nvme", "sata", "harddisk", "enclosure"]
                .iter()
                .any(|s| model.contains(s)),
            "conflicting disk or enclosure identity"
        );
        card_reader |= model.contains("cardreader")
            || model.contains("sdreader")
            || model.contains("sdmmcreader");
    }
    let sd = has("E:ID_DRIVE_FLASH_SD=1");
    ensure!(
        has("E:ID_TYPE=disk")
            && has("E:ID_USB_DRIVER=usb-storage")
            && has("E:ID_USB_INTERFACES=:080650:")
            && (if slots.len() > 1 {
                sd || card_reader
            } else {
                sd && card_reader
            }),
        "no corroborated USB card-reader classification"
    );
    let mut luns = BTreeSet::new();
    let mut devices = BTreeSet::new();
    for slot in slots {
        ensure!(
            slot.removable && luns.insert(slot.lun) && devices.insert(&slot.dev),
            "fixed or ambiguous reader slot"
        );
    }
    let mut populated = slots.iter().filter(|s| s.sectors > 0);
    let selected = populated.next().context("empty reader")?;
    ensure!(
        populated.next().is_none() && selected.dev == dev,
        "empty or ambiguous reader slot"
    );
    ensure!(
        has(&format!("E:ID_INSTANCE=0:{}", selected.lun)),
        "reader LUN mismatch"
    );
    Ok(())
}

// Walk only the selected SCSI target. All logical units must be real,
// directly attached disks on the same USB mass-storage interface.
fn reader_slots(sys: &Path, usb: &Path) -> Result<Vec<Slot>> {
    let device = sys.join("device").canonicalize()?;
    let target = device.parent().context("missing SCSI target")?;
    let interface = target.ancestors().nth(2).context("missing USB interface")?;
    ensure!(
        interface.parent() == Some(usb)
            && interface
                .join("driver")
                .canonicalize()?
                .ends_with("usb-storage")
            && attr(interface, "bInterfaceClass")? == "08"
            && attr(interface, "bInterfaceSubClass")? == "06"
            && attr(interface, "bInterfaceProtocol")? == "50",
        "not a direct USB mass-storage reader"
    );
    let prefix = target
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("target"))
        .context("invalid SCSI target")?;
    let mut slots = Vec::new();
    for entry in fs::read_dir(target)? {
        let path = entry?.path();
        let Some((id, lun)) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.rsplit_once(':'))
        else {
            continue;
        };
        ensure!(
            id == prefix && attr(&path, "type")? == "0" && attr(&path, "state")? == "running",
            "inconsistent SCSI reader target"
        );
        let mut blocks = fs::read_dir(path.join("block"))?;
        let block = blocks.next().context("reader slot has no disk")??.path();
        ensure!(
            blocks.next().is_none() && block.join("device").canonicalize()? == path,
            "ambiguous reader slot topology"
        );
        slots.push(Slot {
            lun: lun.parse()?,
            dev: attr(&block, "dev")?,
            sectors: number(&block, "size")?,
            removable: attr(&block, "removable")? == "1",
        });
    }
    slots.sort_by_key(|s| s.lun);
    Ok(slots)
}

fn inspect(name: &str) -> Result<Card> {
    let sys = fs::canonicalize(Path::new("/sys/class/block").join(name))?;
    ensure!(
        !sys.join("partition").try_exists()? && sys.ends_with(format!("block/{name}")),
        "not a whole disk"
    );
    let whole = node(&sys, false)?;
    let seq = number(&sys, "diskseq")?;
    let path = sys.to_str().context("invalid sysfs path")?.to_owned();
    let mut slots = Vec::new();
    let mut usb_id = String::new();
    let (medium, vendor, model, serial) = if path.contains("/mmc_host/")
        && attr(&sys, "device/type")? == "SD"
    {
        (
            Medium::Sd(attr(&sys, "device/cid")?),
            attr(&sys, "device/manfid")?,
            attr(&sys, "device/name")?,
            attr(&sys, "device/serial")?,
        )
    } else {
        let info = udev(&whole.dev)?;
        ensure!(
            path.contains("/usb") && attr(&sys, "device/type")? == "0",
            "USB transport alone cannot establish SD eligibility; unsupported or ambiguous reader"
        );
        let usb = sys
            .ancestors()
            .find(|p| p.join("idVendor").is_file() && p.join("idProduct").is_file())
            .context("no USB parent")?;
        let serial = attr(usb, "serial")?;
        usb_id = format!("{}:{}", attr(usb, "idVendor")?, attr(usb, "idProduct")?);
        let parent = fs::read_to_string(format!("/run/udev/data/c{}", attr(usb, "dev")?))
            .context("missing USB parent identity")?;
        slots = reader_slots(&sys, usb)?;
        reader(&info, &parent, &serial, &slots, &whole.dev)?;
        ensure!(
            slots
                .iter()
                .any(|s| s.dev == whole.dev && s.sectors == whole.len),
            "reader media changed"
        );
        (
            Medium::UsbSd,
            attr(usb, "manufacturer")?,
            attr(&sys, "device/model")?,
            serial,
        )
    };
    let mut children = Vec::new();
    for entry in fs::read_dir(&sys)? {
        let part = entry?.path();
        if part.is_dir() && part.join("partition").try_exists()? {
            let child = node(&part, true)?;
            ensure!(
                child.len > 0
                    && child.start > 0
                    && child
                        .start
                        .checked_add(child.len)
                        .is_some_and(|end| end <= whole.len),
                "invalid partition bounds"
            );
            children.push(child);
        }
    }
    children.sort_by_key(|n| n.start);
    let card = Card {
        table: String::new(),
        name: name.into(),
        dev: whole.dev.clone(),
        capacity: whole.len.checked_mul(512).context("capacity overflow")?,
        seq,
        path,
        vendor,
        model,
        serial,
        medium,
        slots,
        usb_id,
        removable: attr(&sys, "removable")? == "1",
        read_only: attr(&sys, "ro")? != "0",
        whole,
        children,
    };
    ensure!(
        number(&sys, "queue/logical_block_size")? == 512 && number(&sys, "diskseq")? == seq,
        "sector size or disk sequence changed"
    );
    eligible(&card, &active()?)?;
    Ok(card)
}

fn unique(cards: &[Card]) -> Result<()> {
    let mut serials = BTreeSet::new();
    for card in cards {
        ensure!(
            serials.insert(&card.serial),
            "duplicate card or reader serial; cannot distinguish media"
        );
    }
    Ok(())
}

// For refusals, show only information already exported by the kernel and
// udev. Never open an excluded device to obtain a signature.
fn excluded(name: &str, sys: &Path, reason: &anyhow::Error) {
    eprintln!("Excluded /dev/{name}: {reason:#}");
    let value = |key| attr(sys, key).unwrap_or_else(|_| "unknown".into());
    let (vendor, model, serial) = if sys.join("device/cid").is_file() {
        (
            value("device/manfid"),
            value("device/name"),
            value("device/serial"),
        )
    } else {
        let usb = sys.ancestors().find(|p| p.join("idVendor").is_file());
        let prop = |key| {
            usb.and_then(|p| attr(p, key).ok())
                .unwrap_or_else(|| "unknown".into())
        };
        (prop("manufacturer"), value("device/model"), prop("serial"))
    };
    eprintln!(
        "   manufacturer={vendor:?} model={model:?} serial={serial:?} sectors={:?} (512 bytes each)",
        value("size")
    );
    if let Ok(entries) = fs::read_dir(sys) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.join("partition").is_file() {
                match node(&path, true) {
                    Ok(n) => eprintln!(
                        "   /dev/{} start={} sectors={} udev signature={:?}",
                        n.name, n.start, n.len, n.signature
                    ),
                    Err(_) => {
                        eprintln!("   {:?}: partition details unavailable", entry.file_name())
                    }
                }
            }
        }
    }
}

pub(super) fn discover() -> Result<Vec<Card>> {
    let mut cards = Vec::new();
    for entry in fs::read_dir("/sys/class/block")? {
        let entry = entry?;
        let path = entry.path().canonicalize()?;
        let s = path.to_string_lossy();
        if !(s.contains("/mmc_host/") || s.contains("/usb"))
            || path.join("partition").try_exists()?
        {
            continue;
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid kernel device name"))?;
        if !name.bytes().all(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        match inspect(&name) {
            Ok(mut card) => match card.probe() {
                Ok(()) => cards.push(card),
                Err(e) => excluded(&name, &path, &e),
            },
            Err(e) => excluded(&name, &path, &e),
        }
    }
    unique(&cards)?;
    for (i, card) in cards.iter().enumerate() {
        print!("{}: ", i + 1);
        card.display();
    }
    Ok(cards)
}

impl Card {
    pub fn display(&self) {
        println!(
            "/dev/{} {:?} {:?} serial={} · {} bytes · {:?} removable · diskseq {} · {}",
            self.name,
            self.vendor,
            self.model,
            self.serial,
            self.capacity,
            self.medium,
            self.seq,
            self.dev
        );
        println!(
            "   {} · table {:?} · whole-disk signature {:?}",
            self.path, self.table, self.whole.signature
        );
        if let Some(slot) = self.slots.iter().find(|s| s.dev == self.dev) {
            println!(
                "   USB {} · LUN {} · {} slots",
                self.usb_id,
                slot.lun,
                self.slots.len()
            );
        }
        for n in &self.children {
            println!(
                "   /dev/{}  {}  LBA {}..{}  {:?}",
                n.name,
                n.dev,
                n.start,
                n.start + n.len - 1,
                n.signature
            );
        }
        if self.children.is_empty() {
            println!("   No kernel partitions");
        }
    }

    fn open(&self, write: bool) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(write)
            .custom_flags(libc::O_NOFOLLOW | libc::O_EXCL | libc::O_CLOEXEC)
            .open(format!("/dev/{}", self.name))
            .context("exclusive access unavailable")?;
        let meta = file.metadata()?;
        ensure!(
            meta.file_type().is_block_device() && devnum(meta.rdev()) == self.dev,
            "wrong device node"
        );
        self.check(&file)?;
        Ok(file)
    }

    pub fn check(&self, file: &File) -> Result<()> {
        ensure!(
            query(file, 0x80081280)? == self.seq && query(file, 0x80081272)? == self.capacity,
            "card removed or replaced"
        );
        Ok(())
    }

    fn probe(&mut self) -> Result<()> {
        let file = self.open(false)?;
        self.signatures(&file)
    }

    fn signatures(&mut self, file: &File) -> Result<()> {
        self.table = partitions(file, &self.children)?;
        for node in std::iter::once(&mut self.whole).chain(&mut self.children) {
            let found = signature(file, node.start, node.len)?;
            ensure!(
                node.signature.is_empty() || node.signature == found,
                "signature disagreement on {}",
                node.dev
            );
            node.signature = found;
        }
        self.check(file)?;
        eligible(self, &active()?)
    }

    pub fn exclusive(&self) -> Result<File> {
        let file = self.open(true)?;
        let mut current = inspect(&self.name)?;
        current.signatures(&file)?;
        same(self, Some(&current))?;
        self.check(&file)?;
        Ok(file)
    }
}

fn query(file: &File, request: libc::c_ulong) -> Result<u64> {
    let mut value = 0u64;
    // SAFETY: BLKGETDISKSEQ and BLKGETSIZE64 each write one u64 to a live buffer.
    if unsafe { libc::ioctl(file.as_raw_fd(), request, &mut value) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(value)
}
pub(super) fn flush(file: &File) -> Result<()> {
    file.sync_all()?;
    // SAFETY: BLKFLSBUF takes no pointer; invalidate cached reads on this exclusive fd.
    if unsafe { libc::ioctl(file.as_raw_fd(), 0x1261) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

type Probe = *mut libc::c_void;
#[link(name = "blkid")]
unsafe extern "C" {
    fn blkid_new_probe() -> Probe;
    fn blkid_free_probe(p: Probe);
    fn blkid_probe_set_device(p: Probe, fd: libc::c_int, off: i64, len: i64) -> libc::c_int;
    fn blkid_do_safeprobe(p: Probe) -> libc::c_int;
    fn blkid_probe_get_partitions(p: Probe) -> Probe;
    fn blkid_partlist_numof_partitions(list: Probe) -> i32;
    fn blkid_partlist_get_table(list: Probe) -> Probe;
    fn blkid_parttable_get_type(table: Probe) -> *const libc::c_char;
    fn blkid_partlist_get_partition(list: Probe, n: i32) -> Probe;
    fn blkid_partition_get_start(part: Probe) -> i64;
    fn blkid_partition_get_size(part: Probe) -> i64;
    fn blkid_partition_get_type(part: Probe) -> i32;
    fn blkid_partition_get_flags(part: Probe) -> u64;
    fn blkid_partition_get_type_string(part: Probe) -> *const libc::c_char;
    fn blkid_probe_lookup_value(
        p: Probe,
        key: *const libc::c_char,
        out: *mut *const libc::c_char,
        len: *mut usize,
    ) -> libc::c_int;
}

fn partitions(file: &File, children: &[Node]) -> Result<String> {
    // SAFETY: all list/table/entry pointers are borrowed from the probe while
    // its fd is live. Check each pointer before use and copy out only strings.
    unsafe {
        let probe = blkid_new_probe();
        ensure!(!probe.is_null(), "no partition probe");
        let result = (|| -> Result<String> {
            ensure!(
                blkid_probe_set_device(probe, file.as_raw_fd(), 0, 0) == 0,
                "partition probe failed"
            );
            let list = blkid_probe_get_partitions(probe);
            ensure!(!list.is_null(), "unreadable partition list");
            let count = blkid_partlist_numof_partitions(list);
            ensure!(
                usize::try_from(count)? == children.len(),
                "kernel and disk partition counts differ"
            );
            let table = blkid_partlist_get_table(list);
            if table.is_null() {
                ensure!(count == 0, "missing partition table");
                return Ok("none".into());
            }
            let ty = blkid_parttable_get_type(table);
            ensure!(!ty.is_null(), "unknown partition table");
            let ty = std::ffi::CStr::from_ptr(ty).to_str()?;
            ensure!(matches!(ty, "gpt" | "dos"), "unsupported table {ty}");
            let mut ranges = Vec::new();
            for i in 0..count {
                let part = blkid_partlist_get_partition(list, i);
                ensure!(!part.is_null(), "missing partition");
                ensure!(
                    blkid_partition_get_flags(part) == 0,
                    "bootable or protected partition flags"
                );
                if ty == "dos" {
                    ensure!(
                        matches!(
                            blkid_partition_get_type(part),
                            1 | 4 | 6 | 7 | 11 | 12 | 14 | 0x83
                        ),
                        "protected or unknown MBR partition"
                    );
                } else {
                    let guid = blkid_partition_get_type_string(part);
                    ensure!(!guid.is_null(), "unknown GPT type");
                    let guid = std::ffi::CStr::from_ptr(guid)
                        .to_str()?
                        .to_ascii_lowercase();
                    ensure!(
                        matches!(
                            guid.as_str(),
                            "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7"
                                | "0fc63daf-8483-4772-8e79-3d69d8477de4"
                                | "516e7cb6-6ecf-11d6-8ff8-00022d09712b"
                        ),
                        "EFI, protected or unknown GPT partition {guid}"
                    );
                }
                ranges.push((
                    u64::try_from(blkid_partition_get_start(part))?,
                    u64::try_from(blkid_partition_get_size(part))?,
                ));
            }
            ranges.sort_unstable();
            ensure!(
                ranges
                    .iter()
                    .copied()
                    .eq(children.iter().map(|n| (n.start, n.len)))
                    && children
                        .windows(2)
                        .all(|pair| pair[0].start + pair[0].len <= pair[1].start),
                "ambiguous partition boundaries"
            );
            Ok(ty.to_owned())
        })();
        blkid_free_probe(probe);
        result
    }
}

fn signature(file: &File, start: u64, sectors: u64) -> Result<String> {
    let off = i64::try_from(start)?
        .checked_mul(512)
        .context("offset overflow")?;
    let len = i64::try_from(sectors)?
        .checked_mul(512)
        .context("length overflow")?;
    // SAFETY: libblkid borrows the live fd; copy its NUL-terminated TYPE before
    // freeing the probe. No pointer outlives the allocation.
    unsafe {
        let p = blkid_new_probe();
        ensure!(!p.is_null(), "cannot allocate signature probe");
        let mut value = std::ptr::null();
        let result = if blkid_probe_set_device(p, file.as_raw_fd(), off, len) != 0 {
            Err(anyhow::anyhow!("cannot inspect media"))
        } else {
            match blkid_do_safeprobe(p) {
                1 => Ok(String::new()),
                0 if blkid_probe_lookup_value(
                    p,
                    c"TYPE".as_ptr(),
                    &mut value,
                    std::ptr::null_mut(),
                ) == 0
                    && !value.is_null() =>
                {
                    Ok(std::ffi::CStr::from_ptr(value)
                        .to_string_lossy()
                        .into_owned())
                }
                _ => Err(anyhow::anyhow!("ambiguous or unreadable storage signature")),
            }
        };
        blkid_free_probe(p);
        result
    }
}
#[cfg(test)]
#[path = "linux_ut.rs"]
mod tests;

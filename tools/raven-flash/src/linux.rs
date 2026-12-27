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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Node {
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
    removable: bool,
    read_only: bool,
    whole: Node,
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
            && !card.serial.chars().all(|c| c == '0'),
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

fn active() -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    let mut root = false;
    for line in fs::read_to_string("/proc/self/mountinfo")?.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        ensure!(fields.len() >= 10, "bad mount inventory");
        root |= fields[4] == "/";
        ids.insert(fields[2].to_owned());
    }
    ensure!(root, "missing host root mount");
    for line in fs::read_to_string("/proc/swaps")?.lines().skip(1) {
        let path = line.split_whitespace().next().context("unknown swap")?;
        let meta = fs::metadata(path).context("unresolved swap")?;
        ids.insert(devnum(if meta.file_type().is_block_device() {
            meta.rdev()
        } else {
            meta.dev()
        }));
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
        dev,
        start: if partition { number(path, "start")? } else { 0 },
        len: number(path, "size")?,
        busy,
        signature,
        children: vec![],
    })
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
        let has = |value: &str| info.lines().any(|l| l == value);
        ensure!(
            has("E:ID_BUS=usb")
                && has("E:ID_DRIVE_FLASH_SD=1")
                && !has("E:ID_ATA=1")
                && !has("E:ID_DRIVE_EXTERNAL=1")
                && attr(&sys, "device/type")? == "0",
            "USB transport alone cannot establish SD eligibility; unsupported or ambiguous reader"
        );
        let usb = sys
            .ancestors()
            .find(|p| p.join("idVendor").is_file() && p.join("idProduct").is_file())
            .context("no USB parent")?;
        let serial = attr(usb, "serial")?;
        ensure!(
            has(&format!("E:ID_SERIAL_SHORT={serial}")),
            "unverifiable reader serial"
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
        name: name.into(),
        dev: whole.dev.clone(),
        capacity: whole.len.checked_mul(512).context("capacity overflow")?,
        seq,
        path,
        vendor,
        model,
        serial,
        medium,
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
                Ok(()) => {
                    print!("{}: ", cards.len() + 1);
                    card.display();
                    cards.push(card);
                }
                Err(e) => eprintln!("Excluded /dev/{name}: {e:#}"),
            },
            Err(e) => eprintln!("Excluded /dev/{name}: {e:#}"),
        }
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
            "   {} · whole-disk signature {:?}",
            self.path, self.whole.signature
        );
        for n in &self.children {
            println!(
                "   {}  LBA {}..{}  {:?}",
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
    fn blkid_probe_lookup_value(
        p: Probe,
        key: *const libc::c_char,
        out: *mut *const libc::c_char,
        len: *mut usize,
    ) -> libc::c_int;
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

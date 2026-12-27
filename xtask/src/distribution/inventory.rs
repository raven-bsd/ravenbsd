// SPDX-License-Identifier: BSD-3-Clause
//! Read-only content report for internal UEFI/Pi images and standalone archives.
use super::*;
use raven_initfs::VerifiedInitfs;
use std::io::{Cursor, Read};

pub(super) fn run(args: &[String]) -> Result<()> {
    let (path, kind) = match args {
        [file] if file == "--help" => {
            println!("release-inventory.sh IMAGE | --initfs FILE [--kind uefi|pi4]");
            return Ok(());
        }
        [file] => (file, None),
        [opt, file] if opt == "--initfs" => (file, Some("uefi")),
        [opt, file, k, kind]
            if opt == "--initfs" && k == "--kind" && matches!(kind.as_str(), "pi4" | "uefi") =>
        {
            (file, Some(kind.as_str()))
        }
        _ => bail!("expected an image or --initfs FILE [--kind uefi|pi4]"),
    };
    ensure!(Path::new(path).is_file(), "expected regular image file");
    let raw = fs::read(path)?;
    if let Some(kind) = kind {
        return standalone(&raw, kind);
    }
    let table = raven_proto_block::gpt::scan(&raw).map_err(|e| anyhow::anyhow!("GPT: {e:?}"))?;
    let boot = table
        .partitions
        .iter()
        .find(|p| p.index == 1)
        .context("no boot partition")?;
    let fat = &raw[boot.start_lba as usize * 512..(boot.last_lba as usize + 1) * 512];
    let volume = fatfs::FileSystem::new(
        Cursor::new(fat.to_vec()),
        fatfs::FsOptions::new().update_accessed_date(false),
    )?;
    let mut blob = Vec::new();
    let dir = volume.root_dir();
    if let Ok(kernel) = dir.open_file("kernel8.img") {
        kernel.take(fat.len() as u64).read_to_end(&mut blob)?;
        let disk = table
            .partitions
            .iter()
            .find(|p| p.index == 2)
            .map(|p| ufs_inject::Image::new(path, p.start_lba * 512, p.sectors() * 512));
        report(&verify::archive(&blob)?.1, "pi4", disk.as_ref())
    } else {
        dir.open_file("raven/initfs.img")?
            .take(fat.len() as u64)
            .read_to_end(&mut blob)?;
        standalone(&blob, "uefi")
    }
}

fn standalone(raw: &[u8], kind: &str) -> Result<()> {
    let fs = VerifiedInitfs::parse(raw).map_err(|e| anyhow::anyhow!("initfs: {e:?}"))?;
    ensure!(
        fs.as_initfs().total_len() == raw.len() as u64,
        "trailing data"
    );
    report(&fs, kind, None)
}

fn report(fs: &VerifiedInitfs<'_>, kind: &str, disk: Option<&ufs_inject::Image>) -> Result<()> {
    let bootstrap = kind == "pi4"
        && fs.get("/usr/libexec/bwfm").is_some()
        && fs
            .get("/etc/passwd")
            .is_some_and(|e| e.data.ends_with(b":/usr/bin/rsh\n"));
    if bootstrap {
        verify::storage(fs)?;
    }
    let mut flags = 0;
    let mut flag = |issue: &str, value: &str| {
        println!("release-inventory: flag={issue} {value}");
        flags += 1;
    };
    let mut launchers = BTreeMap::new();
    let mut required = vec![
        "/usr/bin/rsh",
        "/usr/bin/login",
        "/usr/libexec/getty",
        "/etc/passwd",
        "/etc/shadow",
        "/etc/drivers.toml",
    ];
    let session = [
        "/usr/bin/ls",
        "/usr/bin/ping",
        "/usr/bin/brush",
        "/usr/libexec/netd",
        "/etc/services.d/netd.toml",
    ];
    if bootstrap {
        required.extend([
            "/init",
            "/usr/libexec/ld-elf.so.1",
            "/usr/lib/libc.so.1",
            "/usr/libexec/emmc2",
            "/usr/libexec/blockd",
            "/usr/libexec/fsd-ufs",
            "/usr/libexec/vfsd",
            "/usr/libexec/pi4-xhci",
            "/usr/libexec/usb-hid",
            "/usr/libexec/fbconsd",
            "/usr/libexec/consd",
            "/usr/libexec/ptyd",
        ]);
        if let Some(disk) = disk {
            for path in session {
                ufs_inject::lstat(disk, path).map_err(anyhow::Error::msg)?;
            }
        }
    } else {
        required.extend(session);
    }
    if kind == "pi4" {
        required.extend([
            "/usr/libexec/genet",
            "/usr/libexec/devd",
            "/usr/libexec/platd",
            "/etc/services.d/devd.toml",
            "/etc/pi4.dtb",
        ]);
    } else {
        required.extend([
            "/usr/libexec/virtio-net",
            "/usr/libexec/resolvd",
            "/etc/services.d/resolvd.toml",
        ]);
    }
    for path in required {
        if fs.get(path).is_none() {
            flag("missing-critical", &format!("path={path}"));
        }
    }
    for entry in fs.entries() {
        let path = std::str::from_utf8(entry.path)?;
        println!(
            "release-inventory: path={path} size={} mode={:04o} crc={:08x}",
            entry.data.len(),
            entry.mode,
            raven_initfs::crc32(entry.data)
        );
        if verify::native(path).is_err() {
            flag("invalid-path", path);
        }
        if matches!(
            path.rsplit_once('/'),
            Some(("/usr/bin" | "/usr/libexec", _))
        ) {
            let name = path.rsplit('/').next().context("missing basename")?;
            if entry.mode & 0o111 == 0 {
                flag("non-executable", &format!("path={path}"));
            } else if launchers.insert(name, path).is_some() {
                flag("duplicate-launcher", &format!("name={name}"));
            }
        }
        if entry.data.starts_with(b"\x7fELF") && verify::portable(entry.data).is_err() {
            flag("build-path", path);
        }
    }
    let mut contracts = if kind == "pi4" && fs.get("/usr/libexec/bwfm").is_some() {
        vec![
            (
                "/etc/services.d/netd.toml",
                r#"args = ["netd", "wlan", "dhcp-first"]"#,
            ),
            (
                "/etc/services.d/netd.toml",
                r#"namespace_exact = ["sys", "nic", "wlan"]"#,
            ),
            (
                "/etc/services.d/devd.toml",
                r#""radio-probe", "radio-wifi""#,
            ),
        ]
    } else {
        vec![("/etc/services.d/netd.toml", "scheme:nic")]
    };
    if kind == "pi4" {
        contracts.extend([
            ("/etc/services.d/genet.toml", "scheme:nic"),
            ("/etc/services.d/genet.toml", "enable = false"),
            ("/etc/services.d/devd.toml", "platform-root"),
            ("/etc/drivers.toml", "brcm,bcm2711-genet-v5"),
        ]);
    } else {
        contracts.extend([
            ("/etc/services.d/netd.toml", "scheme:net"),
            ("/etc/services.d/resolvd.toml", "scheme:net"),
            ("/etc/drivers.toml", "virtio-net"),
        ]);
    }
    for (path, value) in contracts {
        if bootstrap
            && matches!(
                path,
                "/etc/services.d/netd.toml" | "/etc/services.d/genet.toml"
            )
        {
            if let Some(disk) = disk {
                let bytes = ufs_inject::cat(disk, path).map_err(anyhow::Error::msg)?;
                if memchr::memmem::find(&bytes, value.as_bytes()).is_none() {
                    flag("nic-contract", path);
                }
            }
            continue;
        }
        if !fs
            .get(path)
            .is_some_and(|e| memchr::memmem::find(e.data, value.as_bytes()).is_some())
        {
            flag("nic-contract", path);
        }
    }
    println!(
        "release-inventory: summary entries={} flags={flags} kind={kind}",
        fs.len()
    );
    ensure!(flags == 0, "inventory failed");
    Ok(())
}

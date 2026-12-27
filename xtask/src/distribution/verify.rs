// SPDX-License-Identifier: BSD-3-Clause
//! Validate the bytes a raw writer will copy, without consulting build staging.
use super::*;
use crate::{build::Arch, image, rootfs};
use raven_initfs::VerifiedInitfs;
use std::collections::BTreeSet;
use std::io::{Cursor, Read};
use ufs_inject as ufs;

pub(super) fn portable(bytes: &[u8]) -> Result<()> {
    for marker in ["/.cargo/registry", "/build/work-"] {
        if let Some(pos) = memchr::memmem::find(bytes, marker.as_bytes()) {
            bail!("host path at byte {pos}: {marker}");
        }
    }
    Ok(())
}

pub(super) fn archive(kernel: &[u8]) -> Result<(&[u8], VerifiedInitfs<'_>)> {
    for pos in (4096..kernel.len()).step_by(4096) {
        let bytes = &kernel[pos..];
        if bytes.starts_with(b"RAVENFS1\x02\0\0\0")
            && let Ok(fs) = VerifiedInitfs::parse(bytes)
            && fs.as_initfs().total_len() == bytes.len() as u64
        {
            return Ok((&kernel[..pos], fs));
        }
    }
    bail!("kernel8.img lacks a complete valid v2 initfs")
}

pub(super) fn native(path: &str) -> Result<()> {
    rootfs::validate_native_destination(path)?;
    ensure!(
        path != "/etc/machine-id" && !path.starts_with("/etc/ssh/ssh_host_"),
        "pre-generated machine identity: {path}"
    );
    Ok(())
}

fn data<'a>(fs: &VerifiedInitfs<'a>, path: &str) -> Result<&'a [u8]> {
    Ok(fs
        .get(path)
        .with_context(|| format!("missing initfs {path}"))?
        .data)
}

pub(super) fn storage(fs: &VerifiedInitfs<'_>) -> Result<()> {
    let service: toml::Value = toml::from_str(std::str::from_utf8(data(
        fs,
        "/etc/services.d/fsd-ufs.toml",
    )?)?)?;
    for (field, expected) in [
        ("FSD_UFS_PARTITION", "2"),
        ("FSD_UFS_DEVICE", "block:0"),
        ("FSD_UFS_READ_ONLY", "0"),
    ] {
        ensure!(
            service
                .get("env")
                .and_then(|env| env.get(field))
                .and_then(toml::Value::as_str)
                == Some(expected),
            "invalid embedded {field}"
        );
    }
    ensure!(
        data(fs, "/etc/raven/root-mode")?.trim_ascii() == b"pivot",
        "not a UFS pivot bootstrap"
    );
    Ok(())
}

pub(super) fn executable(path: &str, bytes: &[u8], libraries: &BTreeSet<String>) -> Result<()> {
    if matches!(path, "/etc/brush-compat.sh" | "/usr/bin/uutils-inventory") {
        ensure!(
            bytes.starts_with(b"#!/usr/bin/"),
            "bad interpreter for {path}"
        );
        return Ok(());
    }
    // Shared libraries need no executable entry point. Check their SONAME
    // and dependencies via the existing ELF section reader instead.
    let library = path.strip_prefix("/usr/lib/");
    if library.is_none() {
        let elf =
            raven_elf::Elf::parse(bytes, raven_elf::Machine::Aarch64, 0..0x0000_7fff_ffff_f000)
                .map_err(|err| anyhow::anyhow!("{path}: invalid AArch64 ELF: {err:?}"))?;
        ensure!(elf.entry() != 0, "{path}: missing entry point");
        if matches!(path, "/init" | "/usr/libexec/ld-elf.so.1") {
            ensure!(elf.interp().is_none(), "{path}: unexpected interpreter");
            return Ok(());
        }
    }
    use raven_elf::inspect::{Class, Object};
    let obj = Object::parse(bytes).map_err(|err| anyhow::anyhow!("{path}: ELF: {err:?}"))?;
    ensure!(
        obj.class() == Class::Elf64 && obj.machine() == 183 && obj.object_type() == 3,
        "{path}: expected AArch64 ET_DYN"
    );
    let section = obj
        .sections()
        .find(|s| s.section_type() == 6)
        .with_context(|| format!("{path}: missing dynamic section"))?;
    let mut libc = false;
    let mut soname = None;
    for entry in section.data().chunks_exact(16) {
        let tag = u64::from_le_bytes(entry[..8].try_into()?);
        if tag == 0 {
            break;
        }
        if !matches!(tag, 1 | 14) {
            continue;
        }
        let offset = u32::try_from(u64::from_le_bytes(entry[8..].try_into()?))?;
        let name = obj
            .string(section.link() as usize, offset)
            .context("invalid dynamic library name")?;
        if tag == 14 {
            soname = Some(name);
        } else {
            ensure!(
                matches!(name, "libc.so.1" | "libssl.so.3" | "libcrypto.so.3")
                    && libraries.contains(name),
                "{path}: unresolved dependency {name}"
            );
            libc |= name == "libc.so.1";
        }
    }
    ensure!(
        library.is_none() || soname == library,
        "{path}: wrong SONAME"
    );
    ensure!(
        libc || library == Some("libc.so.1"),
        "{path}: missing NEEDED libc.so.1"
    );
    Ok(())
}

pub(super) fn radio_package(disk: &ufs::Image) -> Result<()> {
    use raven_pi4::firmware::{Package, UFS_DIRECTORY};
    let read = |name: &str| -> Result<Vec<u8>> {
        let path = format!("{UFS_DIRECTORY}/{name}");
        let attr = ufs::lstat(disk, &path).map_err(anyhow::Error::msg)?;
        ensure!(
            ufs::type_name(attr.kind) == "file" && (attr.uid, attr.gid, attr.mode) == (0, 0, 0o444),
            "invalid Cypress file {name}"
        );
        ufs::cat(disk, &path).map_err(anyhow::Error::msg)
    };
    let list = read("SHA256SUMS")?;
    let package = Package::verify(&list).context("unapproved Cypress firmware manifest")?;
    let mut files = Vec::new();
    for sub in ["", "/bluetooth", "/wifi"] {
        let path = format!("{UFS_DIRECTORY}{sub}");
        let attr = ufs::lstat(disk, &path).map_err(anyhow::Error::msg)?;
        ensure!(
            ufs::type_name(attr.kind) == "directory",
            "invalid Cypress directory {path}"
        );
        for name in ufs::list(disk, &path).map_err(anyhow::Error::msg)? {
            if sub.is_empty() && matches!(name.as_str(), "bluetooth" | "wifi" | "SHA256SUMS") {
                continue;
            }
            files.push(format!("{sub}/{name}").trim_start_matches('/').to_owned());
        }
    }
    files.sort();
    ensure!(
        package.verify_files(files.iter().map(String::as_str), read)?,
        "incorrect UFS Cypress package"
    );
    Ok(())
}

fn modes(profile: &crate::profiles::Profile, arch: Arch) -> BTreeMap<&str, u32> {
    let mut result = BTreeMap::new();
    for prog in &profile.initfs.programs {
        result.insert(prog.path.as_str(), prog.mode);
    }
    for file in &profile.initfs.files {
        result.insert(file.path.as_str(), file.mode);
    }
    for (path, _) in crate::initfs::dynamic_stage_files(arch, profile.initfs.dynamic) {
        result.insert(path, 0o755);
    }
    result
}

// A dependency present only on UFS cannot satisfy an early executable.
// Both inventories are independently checked for missing files and SONAMEs.
pub(super) fn libraries(profile: &crate::profiles::Profile, arch: Arch) -> BTreeSet<String> {
    modes(profile, arch)
        .into_keys()
        .filter_map(|path| path.strip_prefix("/usr/lib/").map(str::to_owned))
        .collect()
}

fn check_file(
    arch: Arch,
    path: &str,
    mode: u32,
    bytes: &[u8],
    libraries: &BTreeSet<String>,
) -> Result<()> {
    native(path)?;
    if bytes.starts_with(b"\x7fELF") {
        portable(bytes).with_context(|| path.to_string())?;
    }
    crate::initfs::require_dynamic_application(arch, path, bytes)?;
    if mode & 0o111 != 0 {
        executable(path, bytes, libraries)?;
    }
    Ok(())
}

fn check_root(
    root: &Path,
    p: &Profile,
    fs: &VerifiedInitfs<'_>,
    disk: &ufs::Image,
    inputs: &[Input],
) -> Result<()> {
    let report = ufs::fsck(disk).map_err(anyhow::Error::msg)?;
    ensure!(report.is_clean(), "UFS fsck: {:?}", report.findings);
    if p.payload == rootfs::RADIO_PROFILE {
        radio_package(disk)?;
        ensure!(
            data(fs, "/usr/libexec/bwfm")?.starts_with(b"\x7fELF"),
            "missing BWFM executable"
        );
    } else {
        ensure!(
            fs.get("/usr/libexec/bwfm").is_none()
                && ufs::lstat(disk, raven_pi4::firmware::UFS_DIRECTORY).is_err(),
            "unexpected radio payload"
        );
    }
    for name in ufs::list(disk, "/").map_err(anyhow::Error::msg)? {
        native(&format!("/{name}"))?;
    }
    for dir in ["/usr", "/etc", "/etc/ssh"] {
        for name in ufs::list(disk, dir).map_err(anyhow::Error::msg)? {
            native(&format!("{dir}/{name}"))?;
        }
    }
    let arch = Arch::parse(&p.architecture).context("architecture")?;
    let payload = crate::profiles::Profile::load_relaxed(root, &p.payload)?;
    let boot_name = image::ufs_boot_profile(root, &p.payload);
    let boot =
        crate::profiles::Profile::load_relaxed(root, boot_name.as_ref().unwrap_or(&p.payload))?;
    let spec = rootfs::load_spec(&rootfs::spec_path(root, &p.payload).context("root spec")?)?;
    let mut expected = modes(&boot, arch);
    let boot_libraries = libraries(&boot, arch);
    for file in &boot.initfs.files {
        if !file.generated && !file.src.starts_with("build/") {
            let source = crate::initfs::source_path(root, arch, &file.src);
            ensure!(
                data(fs, &file.path)?
                    == fs::read(&source).with_context(|| source.display().to_string())?,
                "profile data mismatch: {}",
                file.path
            );
        }
    }
    for entry in fs.entries() {
        let path = std::str::from_utf8(entry.path)?;
        ensure!(
            expected.remove(path) == Some(entry.mode),
            "unexpected initfs entry or mode: {path}"
        );
        check_file(arch, path, entry.mode, entry.data, &boot_libraries)?;
    }
    ensure!(expected.is_empty(), "missing bootstrap files: {expected:?}");
    let read = |path: &str| ufs::cat(disk, path).map_err(anyhow::Error::msg);
    let mut required = modes(&payload, arch);
    let root_libraries = libraries(&payload, arch);
    let mut owners = BTreeMap::new();
    for file in &payload.initfs.files {
        owners.insert(file.path.as_str(), (file.uid, file.gid));
    }
    for file in &spec.files {
        required.insert(&file.path, file.mode);
        owners.insert(file.path.as_str(), (file.uid, file.gid));
    }
    for (path, mode) in required {
        let attr = ufs::lstat(disk, path)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("UFS {path}"))?;
        ensure!(
            (attr.uid, attr.gid) == owners.get(path).copied().unwrap_or_default(),
            "unexpected UFS ownership: {path}"
        );
        ensure!(
            ufs::type_name(attr.kind) == "file" && u32::from(attr.mode) == mode,
            "UFS mode/type mismatch for {path}: {:o} expected {mode:o}",
            attr.mode
        );
        let actual = read(path)?;
        check_file(arch, path, mode, &actual, &root_libraries)?;
        if let Some(overlay) = spec.files.iter().find(|f| f.path == path) {
            if overlay.src == "build/brush" {
                ensure!(actual == read("/usr/bin/brush")?, "invalid shell");
            } else {
                ensure!(
                    !overlay.generated && actual == fs::read(root.join(&overlay.src))?,
                    "invalid UFS overlay {path}"
                );
            }
        } else if let Some(file) = payload
            .initfs
            .files
            .iter()
            .find(|f| f.path == path && !f.generated && !f.src.starts_with("build/"))
        {
            let source = crate::initfs::source_path(root, arch, &file.src);
            ensure!(
                actual == fs::read(source)?,
                "UFS profile data mismatch: {path}"
            );
        } else if let Some(entry) = fs.get(path) {
            ensure!(actual == entry.data, "bootstrap and UFS differ: {path}");
        }
    }
    for dir in &spec.directories {
        let a = ufs::lstat(disk, &dir.path).map_err(anyhow::Error::msg)?;
        ensure!(
            ufs::type_name(a.kind) == "directory"
                && (u32::from(a.mode), a.uid, a.gid) == (dir.mode, dir.uid, dir.gid),
            "bad UFS directory {}",
            dir.path
        );
    }
    let ca = read("/usr/share/ca-certificates/ca-bundle.pem")?;
    ensure!(
        read("/etc/ssl/cert.pem")? == ca,
        "OpenSSL trust store mismatch"
    );
    ensure!(
        digest(&ca)
            == inputs
                .iter()
                .find(|i| i.path.starts_with("ca/"))
                .context("CA pin")?
                .sha256,
        "distribution CA bundle mismatch"
    );
    for path in [
        "/init",
        "/usr/lib/libc.so.1",
        "/usr/libexec/ld-elf.so.1",
        "/usr/libexec/genet",
        "/usr/libexec/platd",
        "/usr/libexec/fbconsd",
        "/usr/libexec/consd",
        "/usr/libexec/usb-hid",
        "/usr/libexec/blockd",
        "/usr/libexec/fsd-ufs",
        "/usr/libexec/emmc2",
        "/usr/libexec/pi4-xhci",
        "/usr/libexec/getty",
        "/usr/bin/login",
        "/usr/bin/rsh",
    ] {
        ensure!(
            data(fs, path)?.starts_with(b"\x7fELF"),
            "missing bootstrap ELF: {path}"
        );
    }
    for path in [
        "/usr/lib/libssl.so.3",
        "/usr/lib/libcrypto.so.3",
        "/usr/bin/openrsync",
        "/usr/bin/raven",
        "/usr/bin/brush",
        "/usr/bin/rtop",
        "/usr/libexec/netd",
    ] {
        ensure!(read(path)?.starts_with(b"\x7fELF"), "missing ELF: {path}");
    }
    let fallback = fs::read_to_string(root.join("tests/fixtures/pi4-platd/pi4-platd.dtb.hex"))?;
    let hex: String = fallback
        .lines()
        .filter(|l| !l.starts_with('#'))
        .flat_map(str::split_whitespace)
        .collect();
    let dtb = data(fs, "/etc/pi4.dtb")?;
    ensure!(
        dtb.starts_with(b"\xd0\x0d\xfe\xed")
            && hex.len() == 2 * dtb.len()
            && hex
                .as_bytes()
                .chunks_exact(2)
                .zip(dtb)
                .all(|(pair, byte)| std::str::from_utf8(pair)
                    .ok()
                    .and_then(|s| u8::from_str_radix(s, 16).ok())
                    == Some(*byte)),
        "invalid devd fallback DTB"
    );
    let console: toml::Value =
        toml::from_str(std::str::from_utf8(data(fs, "/etc/raven/autologin.toml")?)?)?;
    ensure!(
        console["console"]["enabled"].as_bool() == Some(false)
            && fs.get("/etc/shadow").is_some_and(|e| e.mode == 0o600)
            && read("/etc/raven/autologin.toml")? == data(fs, "/etc/raven/autologin.toml")?
            && read("/etc/shadow")? == data(fs, "/etc/shadow")?
            && std::str::from_utf8(&read("/etc/passwd")?)?
                .lines()
                .any(|l| l.starts_with("root:x:0:0:") && l.ends_with(":/usr/bin/brush"))
            && std::str::from_utf8(&read("/etc/mounts")?)?
                .lines()
                .any(|l| l == "/ ufs:"),
        "invalid login or root mount policy"
    );
    for path in [
        "/etc/services.d/getty.toml",
        "/etc/services.d/fbconsd.toml",
        "/etc/services.d/consd.toml",
        "/etc/services.d/usb-hid.toml",
        "/etc/ssh/sshd_config",
        "/usr/libexec/sshd",
        "/usr/bin/ssh",
        "/usr/bin/scp",
        "/usr/bin/sftp",
    ] {
        ensure!(
            !read(path)?.is_empty(),
            "missing login or transfer dependency {path}"
        );
    }
    drivers(
        std::str::from_utf8(data(fs, "/etc/drivers.toml")?)?,
        std::str::from_utf8(&read("/etc/services.d/genet.toml")?)?,
    )
}

pub(super) fn drivers(config: &str, genet: &str) -> Result<()> {
    let service: toml::Value = toml::from_str(genet)?;
    ensure!(
        service.get("enable").and_then(toml::Value::as_bool) == Some(false),
        "only devd may launch genet"
    );
    let drivers: toml::Value = toml::from_str(config)?;
    let rows = drivers
        .get("driver")
        .and_then(toml::Value::as_array)
        .context("driver table")?;
    for driver in ["genet", "platd", "emmc2"] {
        let found: Vec<_> = rows
            .iter()
            .filter(|row| row.get("name").and_then(toml::Value::as_str) == Some(driver))
            .collect();
        ensure!(
            found.len() == 1
                && found[0]["exec"].as_str() == Some(&format!("/usr/libexec/{driver}")),
            "expected one {driver} driver"
        );
        let args = found[0]
            .get("args")
            .and_then(toml::Value::as_array)
            .context("driver arguments")?;
        let expected: &[&str] = match driver {
            "platd" => &[
                "bar=0",
                "bar=1",
                "resources=dma",
                "dma_size=256",
                "mailbox=3:64",
                "gpio=4:180",
                "dma=5:256",
            ],
            "genet" => &[
                "bar=0",
                "resources=dma+irq",
                "dma_size=1048576",
                "serve",
                "slots=platform",
            ],
            _ => &["bar=0", "resources=dma+irq"],
        };
        ensure!(
            args.iter()
                .map(toml::Value::as_str)
                .eq(expected.iter().copied().map(Some)),
            "invalid {driver} grants"
        );
    }
    Ok(())
}

pub(super) fn inspect(
    root: &Path,
    path: &Path,
    p: &Profile,
    inputs: &[Input],
    short: &str,
    epoch: u64,
) -> Result<serde_json::Value> {
    ensure!(
        p.platform == "pi4" && p.architecture == "aarch64",
        "unsupported distribution layout"
    );
    let size = rootfs::incremental_root_size(root, &p.payload)?;
    let start = image::ROOT_START_LBA;
    let bytes = (start + image::GPT_ENTRY_SECTORS + 1) * 512 + size;
    let attr = path.metadata()?;
    ensure!(
        attr.is_file() && attr.len() == bytes,
        "expected a regular {bytes}-byte image"
    );
    let raw = fs::read(path)?;
    let gpt = raven_proto_block::gpt::scan(&raw).map_err(|e| anyhow::anyhow!("GPT: {e:?}"))?;
    ensure!(
        gpt.noncanonical_backup_lba.is_none()
            && gpt.partitions.len() == 2
            && raw[584..592] == 2_u64.to_le_bytes(),
        "distribution GPT must span exactly the image"
    );
    let mut layout = Vec::new();
    for (i, (name, lba, len, kind)) in [
        (
            "BOOT",
            image::ESP_START_LBA,
            image::ESP_SECTORS,
            crate::gpt::TYPE_ESP,
        ),
        ("ROOT", start, size / 512, rootfs::TYPE_FREEBSD_UFS),
    ]
    .into_iter()
    .enumerate()
    {
        let part = &gpt.partitions[i];
        let off = 1024 + 128 * i;
        ensure!(
            part.index as usize == i + 1
                && part.name == name
                && part.start_lba == lba
                && part.sectors() == len
                && raw[off..off + 16] == kind,
            "wrong GPT partition {name}"
        );
        layout.push(serde_json::json!({"index":i+1,"name":name,"start_lba":lba,"sectors":len}));
    }
    let fat = &raw[(image::ESP_START_LBA * 512) as usize..(start * 512) as usize];
    let volume = fatfs::FileSystem::new(
        Cursor::new(fat.to_vec()),
        fatfs::FsOptions::new().update_accessed_date(false),
    )?;
    let read = |name: &str| -> Result<Vec<u8>> {
        let mut contents = vec![];
        volume
            .root_dir()
            .open_file(name)?
            .take(fat.len() as u64)
            .read_to_end(&mut contents)?;
        Ok(contents)
    };
    for input in inputs {
        if let Some((_, file)) = input.path.split_once("/boot/") {
            ensure!(
                digest(&read(file)?) == input.sha256,
                "firmware mismatch {file}"
            );
        }
    }
    let profile = crate::profiles::Profile::load_relaxed(root, &p.payload)?;
    ensure!(
        read("config.txt")?
            == crate::pi::boot_config(Some(&profile.boot.cmdline))?
                .0
                .as_bytes()
            && read("hdmi.txt")? == crate::pi::HDMI_TXT.as_bytes()
            && read("cmdline.txt")? == format!("{}\n", profile.boot.cmdline).as_bytes(),
        "boot configuration mismatch"
    );
    let kernel = read("kernel8.img")?;
    let (flat, fs) = archive(&kernel)?;
    crate::build::verify_release_build_id(flat, short, false)?;
    ensure!(fs.image_epoch() == epoch, "initfs epoch mismatch");
    storage(&fs)?;
    println!(
        "GPT, FAT, kernel {short} and {} initfs CRCs verified; checking UFS",
        fs.len()
    );
    check_root(
        root,
        p,
        &fs,
        &ufs::Image::new(path, start * 512, size),
        inputs,
    )?;
    Ok(
        serde_json::json!({"size":bytes,"sha256":digest(&raw),"partitions":layout,"verification":"passed"}),
    )
}

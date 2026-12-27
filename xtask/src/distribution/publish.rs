// SPDX-License-Identifier: BSD-3-Clause
//! A single relative symlink switch commits all three public files together.
use super::*;
use serde_json::{Value, json};
use std::{os::unix::fs::symlink, time::Instant};

pub(super) fn generation(
    dir: &Path,
    name: &str,
    stage: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let temp = tempfile::Builder::new()
        .prefix(&format!(".{name}-"))
        .tempdir_in(dir)?;
    stage(temp.path())?;
    let current = format!(".{name}-current");
    for suffix in ["img", "img.sha256", "manifest.json"] {
        let file = format!("ravenbsd-{name}.{suffix}");
        let src = temp.path().join(&file);
        ensure!(src.symlink_metadata()?.is_file(), "incomplete image set");
        fs::File::open(src)?.sync_all()?;
        let dest = dir.join(&file);
        let target = Path::new(&current).join(&file);
        if dest.is_symlink() {
            ensure!(
                fs::read_link(dest)? == target,
                "unexpected public link {file}"
            );
        } else {
            symlink(target, dest)?;
        }
    }
    fs::File::open(temp.path())?.sync_all()?;
    let new = temp.keep();
    let next = new.join(".next");
    symlink(new.file_name().context("missing generation")?, &next)?;
    fs::rename(next, dir.join(current))?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

fn check(
    root: &Path,
    image: &Path,
    p: &Profile,
    inputs: &[Input],
    metadata: &Value,
) -> Result<Value> {
    let short = metadata["kernel_revision"]
        .as_str()
        .context("kernel revision")?;
    let epoch = metadata
        .get("initfs_epoch")
        .unwrap_or(&metadata["epoch"])
        .as_u64()
        .context("epoch")?;
    let mut manifest = verify::inspect(root, image, p, inputs, short, epoch)?;
    manifest
        .as_object_mut()
        .context("image metadata")?
        .extend(metadata.as_object().context("source metadata")?.clone());
    Ok(manifest)
}

fn checksum(manifest: &Value, file: &str) -> Result<String> {
    Ok(format!(
        "{}  {file}\n",
        manifest["sha256"].as_str().context("missing checksum")?
    ))
}

pub(super) fn run(
    root: &Path,
    work: &Path,
    name: &str,
    p: &Profile,
    inputs: &[Input],
    build: bool,
    lock: &fs::File,
) -> Result<()> {
    let start = Instant::now();
    let head = crate::repo::head_info(root)?;
    ensure!(!head.dirty, "release images require a clean Git checkout");
    let dir = root.join("build/images");
    pipeline::directory(&dir)?;
    let file = format!("ravenbsd-{name}.img");
    let sum = format!("{file}.sha256");
    let json_file = format!("ravenbsd-{name}.manifest.json");
    let revision = pipeline::output(root, "git", &["rev-parse", "HEAD"])?;
    let kernel: toml::Value = toml::from_str(&fs::read_to_string(root.join("kernel/Cargo.toml"))?)?;
    let mut locks = BTreeMap::new();
    for path in [
        "Cargo.lock",
        "userland/brush/Cargo.lock",
        "userland/uutils/Cargo.lock",
        "addons/raven-setup-tui/Cargo.lock",
        "addons/rtop/Cargo.lock",
    ] {
        locks.insert(path, digest(&fs::read(root.join(path))?));
    }
    let mut trees = BTreeMap::new();
    for path in [
        "addons/tls/openssl",
        "addons/ssh/openssh",
        "tools/libc-world/patches/openrsync",
        "addons/drivers/rump",
    ] {
        trees.insert(
            path,
            pipeline::output(root, "git", &["rev-parse", &format!("HEAD:{path}")])?,
        );
    }
    if p.payload == crate::rootfs::RADIO_PROFILE {
        let lockfile = "addons/drivers/rump/sdio-owner/Cargo.lock";
        locks.insert(lockfile, digest(&fs::read(root.join(lockfile))?));
        for path in ["addons/wpa", raven_pi4::firmware::SOURCE_DIRECTORY] {
            trees.insert(
                path,
                pipeline::output(root, "git", &["rev-parse", &format!("HEAD:{path}")])?,
            );
        }
    }
    let (payload_revision, default_epoch) = incremental::payload_revision(root)?;
    let explicit_epoch = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .filter(|_| build)
        .map(|s| s.parse::<u32>())
        .transpose()
        .context("invalid SOURCE_DATE_EPOCH")?;
    let epoch = explicit_epoch.unwrap_or(default_epoch);
    let mut metadata = json!({
        "version":kernel["package"]["version"].as_str().context("missing kernel version")?,"revision":revision,"kernel_revision":head.short,
        "dirty":head.dirty,"profile":name,"architecture":p.architecture,"platform":p.platform,
        "dependencies":inputs,"cargo_locks_sha256":locks,"source_trees":trees,
        "epoch":epoch,
        "toolchain":{"rustc":pipeline::output(root,"rustc",&["--version"])?,
            "target_rustc":pipeline::output(root,"rustc",&["+ravenbsd","--version"])?,
            "cargo":pipeline::output(root,"cargo",&["--version"])?,
            "linker":pipeline::output(root,"ld.lld",&["--version"])?,
            "clang":pipeline::output(root,"clang",&["--version"])?.lines().next()},
    });
    let mut boot_epoch = epoch;
    if let Some(name) = crate::image::ufs_boot_profile(root, &p.payload) {
        if explicit_epoch.is_none() {
            boot_epoch = incremental::bootstrap_epoch(root, &name)?;
        }
        metadata["initfs_epoch"] = json!(boot_epoch);
    }
    let clean = std::env::var("CLEAN").as_deref() == Ok("1");
    if build {
        println!("Verifying source inputs");
        let cache = root.join("build/sources");
        pipeline::directory(&cache)?;
        fetch(&cache, inputs)?;
    }
    if !build || (!clean && work.join("published").is_file() && dir.join(&json_file).is_file()) {
        for item in [&file, &json_file, &sum] {
            ensure!(
                dir.join(item).is_file(),
                "missing regular release file {item}; run make image PROFILE={name} CLEAN=1"
            );
        }
        let saved: Value = serde_json::from_slice(&fs::read(dir.join(&json_file))?)?;
        if !build {
            metadata["epoch"] = saved["epoch"].clone();
            if metadata.get("initfs_epoch").is_some() {
                metadata["initfs_epoch"] = saved["initfs_epoch"].clone();
            }
        }
        if metadata
            .as_object()
            .context("metadata")?
            .iter()
            .all(|(k, v)| saved.get(k) == Some(v))
        {
            let actual = check(root, &dir.join(&file), p, inputs, &metadata)?;
            ensure!(
                saved == actual && fs::read_to_string(dir.join(&sum))? == checksum(&actual, &file)?,
                "published image, checksum and manifest disagree; rebuild with CLEAN=1"
            );
            println!(
                "[{}s] Verified {} {}",
                start.elapsed().as_secs(),
                dir.join(file).display(),
                actual["sha256"]
            );
            return Ok(());
        }
        ensure!(
            build,
            "manifest does not match the selected source revision, profile or toolchain"
        );
    }
    let key = digest(&serde_json::to_vec(&(
        &payload_revision,
        epoch,
        boot_epoch,
        p,
        inputs,
        &metadata["toolchain"],
    ))?);
    let stamp = work.join("filesystems.json");
    let filesystems = incremental::filesystems(work, p);
    let reused = pipeline::build(
        root,
        work,
        p,
        inputs,
        lock,
        &pipeline::BuildInputs {
            epoch,
            boot_epoch,
            key: &key,
            tools: &digest(&serde_json::to_vec(&metadata["toolchain"])?),
        },
    )?;
    println!("[{}s] Verifying completed image", start.elapsed().as_secs());
    generation(&dir, name, |stage| {
        let image = stage.join(&file);
        fs::rename(work.join("candidate.img"), &image)?;
        let manifest = check(root, &image, p, inputs, &metadata)?;
        fs::write(stage.join(&sum), checksum(&manifest, &file)?)?;
        fs::write(
            stage.join(&json_file),
            serde_json::to_vec_pretty(&manifest)?,
        )?;
        ensure!(
            !crate::repo::head_info(root)?.dirty
                && pipeline::output(root, "git", &["rev-parse", "HEAD"])? == revision,
            "source changed during build"
        );
        Ok(())
    })?;
    if !reused {
        incremental::Stamp::save(&stamp, &key, &filesystems)?;
    }
    fs::write(work.join("published"), revision)?;
    println!(
        "[{}s] Published {}: {}",
        start.elapsed().as_secs(),
        dir.display(),
        fs::read_to_string(dir.join(sum))?
    );
    Ok(())
}

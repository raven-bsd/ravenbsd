// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Public distribution profiles and their verified source inputs.

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path, process::Command};
pub(crate) mod incremental;
mod inventory;
mod pipeline;
pub(crate) use pipeline::compiler;
mod publish;
mod verify;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    architecture: String,
    platform: String,
    description: String,
    payload: String,
    sources: String,
}

fn catalog(root: &Path) -> Result<BTreeMap<String, Profile>> {
    Ok(toml::from_str(&fs::read_to_string(
        root.join("profiles/distributions.toml"),
    )?)?)
}

pub(super) fn run(args: &[String]) -> Result<()> {
    if let [op, rest @ ..] = args
        && op == "inventory"
    {
        return inventory::run(rest);
    }
    let root = crate::repo::find_root(&std::env::current_dir()?)?;
    let profiles = catalog(&root)?;
    if args == ["profiles"] {
        for (name, p) in profiles {
            println!(
                "{name:18} {:10} {:10} {}",
                p.architecture, p.platform, p.description
            );
        }
        return Ok(());
    }
    let [action, name] = args else {
        bail!("expected an operation and PROFILE; see make profiles")
    };
    let p = profiles
        .get(name)
        .with_context(|| format!("unknown public profile `{name}`; see make profiles"))?;
    let build = root.join("build");
    pipeline::directory(&build)?;
    let lock = pipeline::lock(&build, name)?;
    let work = build.join(format!("work-{name}"));
    if action == "clean" || (action == "image" && std::env::var("CLEAN").as_deref() == Ok("1")) {
        if work.try_exists()? {
            pipeline::directory(&work)?;
            fs::remove_dir_all(&work)?;
        }
        if action == "clean" {
            return Ok(());
        }
    }
    let inputs = sources(&root, p)?;
    match action.as_str() {
        "fetch" => fetch(&root.join("build/sources"), &inputs),
        "image" | "verify" => {
            publish::run(&root, &work, name, p, &inputs, action == "image", &lock)
        }
        _ => bail!("unknown distribution operation `{action}`"),
    }
}

#[derive(Deserialize, Serialize, PartialEq, Debug)]
struct Input {
    path: String,
    url: String,
    revision: String,
    sha256: String,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn sources(root: &Path, p: &Profile) -> Result<Vec<Input>> {
    #[derive(Deserialize)]
    struct Donor {
        base: String,
        revision: String,
        files: BTreeMap<String, String>,
        #[serde(default)]
        radio: BTreeMap<String, String>,
    }
    let donors: BTreeMap<String, Donor> =
        toml::from_str(&fs::read_to_string(root.join("profiles").join(&p.sources))?)?;
    let mut list = Vec::new();
    for (name, mut d) in donors {
        if p.payload == crate::rootfs::RADIO_PROFILE {
            d.files.remove("boot/overlays/disable-bt.dtbo");
            d.files.extend(d.radio);
        }
        if matches!(
            p.payload.as_str(),
            "pi4-rootfs" | crate::rootfs::RADIO_PROFILE
        ) {
            if name == "netbsd" {
                let audio: BTreeMap<String, String> = serde_json::from_slice(&fs::read(
                    root.join("addons/drivers/rump/vcaudio-inputs.json"),
                )?)?;
                for (path, hash) in audio {
                    if d.files.get(&path).is_some_and(|existing| existing != &hash) {
                        anyhow::bail!("conflicting NetBSD source pin: {path}");
                    }
                    d.files.insert(path, hash);
                }
            }
        }
        for (file, sha256) in d.files {
            list.push(Input {
                path: format!("{name}/{}/{file}", d.revision),
                url: format!("{}/{}/{file}", d.base, d.revision),
                revision: d.revision.clone(),
                sha256,
            });
        }
    }
    list.push(openrsync(root)?);
    list.push(terminus_font());
    list.push(Input {
        path: "ca/cacert-2025-12-02.pem".into(),
        url: "https://curl.se/ca/cacert-2025-12-02.pem".into(),
        revision: "2025-12-02".into(),
        sha256: "f1407d974c5ed87d544bd931a278232e13925177e239fca370619aba63c757b4".into(),
    });
    Ok(list)
}

/// Upstream Terminus Font release archive cached like every other build input.
///
/// `crates/raven-fb/build.rs` converts the vendored, unmodified BDF subset into
/// embedded bitmap tables so host and target builds remain offline-safe; this
/// pin keeps the original archive in the shared verified-source cache and
/// records its exact SHA-256 for release provenance.
fn terminus_font() -> Input {
    Input {
        path: "terminus/terminus-font-4.49.1.tar.gz".into(),
        url: "https://downloads.sourceforge.net/project/terminus-font/terminus-font-4.49/terminus-font-4.49.1.tar.gz".into(),
        revision: "4.49.1".into(),
        sha256: "d961c1b781627bf417f9b340693d64fc219e0113ad3a3af1a3424c7aa373ef79".into(),
    }
}

fn openrsync(root: &Path) -> Result<Input> {
    let world: toml::Value =
        toml::from_str(&fs::read_to_string(root.join("libc/ravenlibc/world.toml"))?)?;
    let pkg = world["package"]
        .as_array()
        .context("missing world packages")?
        .iter()
        .find(|v| v["name"].as_str() == Some("openrsync"))
        .context("missing openrsync")?;
    let field = |key: &str| {
        pkg[key]
            .as_str()
            .with_context(|| format!("openrsync lacks {key}"))
    };
    Ok(Input {
        path: format!("world/{}", field("tarball")?),
        url: field("url")?
            .replace("https://github.com/", "https://codeload.github.com/")
            .replace("/archive/", "/tar.gz/")
            .trim_end_matches(".tar.gz")
            .into(),
        revision: field("version")?.into(),
        sha256: field("sha256")?.into(),
    })
}

pub(crate) fn world_cache(root: &Path) -> Result<std::path::PathBuf> {
    let cache = root.join("build/sources");
    fetch(&cache, &[openrsync(root)?])?;
    Ok(cache.join("world"))
}

pub(crate) fn firmware(root: &Path, profile: &str) -> Result<std::path::PathBuf> {
    let cache = root.join("build/sources");
    let name = if profile == crate::rootfs::RADIO_PROFILE {
        profile
    } else {
        "pi4"
    };
    let pins: Vec<_> = sources(root, &catalog(root)?[name])?
        .into_iter()
        .filter(|i| i.path.starts_with("rpi-firmware/"))
        .collect();
    fetch(&cache, &pins)?;
    Ok(cache
        .join("rpi-firmware")
        .join(&pins.first().context("missing firmware pin")?.revision)
        .join("boot"))
}

fn acquire(
    path: &Path,
    expected: &str,
    download: impl FnOnce(&Path) -> Result<()>,
) -> Result<bool> {
    if path.try_exists()? {
        ensure!(
            path.symlink_metadata()?.is_file() && digest(&fs::read(path)?) == expected,
            "corrupt cached source {}; remove it and retry",
            path.display()
        );
        return Ok(false);
    }
    let parent = path.parent().context("source has no directory")?;
    fs::create_dir_all(parent)?;
    let tmp = tempfile::NamedTempFile::new_in(parent)?;
    download(tmp.path())?;
    ensure!(
        digest(&fs::read(tmp.path())?) == expected,
        "source SHA-256 mismatch: {}",
        path.display()
    );
    tmp.persist(path)?;
    Ok(true)
}

fn fetch(cache: &Path, inputs: &[Input]) -> Result<()> {
    pipeline::directory(cache)?;
    let mut fetched = 0;
    for input in inputs {
        let mut path = cache.to_owned();
        let mut parts = Path::new(&input.path).components().peekable();
        while let Some(part) = parts.next() {
            ensure!(
                matches!(part, std::path::Component::Normal(_)),
                "invalid source path"
            );
            path.push(part);
            if parts.peek().is_some() {
                pipeline::directory(&path)?;
            }
        }
        if acquire(&cache.join(&input.path), &input.sha256, |file| {
            println!("fetch {}", input.url);
            let mut cmd = Command::new("curl");
            cmd.args(["-q", "--proto", "=https", "-fsSL", "--retry", "3", "-o"])
                .arg(file)
                .arg(&input.url);
            ensure!(cmd.status()?.success(), "failed: {cmd:?}");
            Ok(())
        })? {
            fetched += 1;
        }
    }
    println!(
        "{} sources verified ({fetched} fetched, {} reused)",
        inputs.len(),
        inputs.len() - fetched
    );
    Ok(())
}

#[cfg(test)]
#[path = "distribution_ut.rs"]
mod tests;

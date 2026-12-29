// SPDX-License-Identifier: BSD-3-Clause
//! Reuse only private, content-checked outputs. Cargo owns its target directories.
use super::*;
use std::path::PathBuf;

// Keep the default filesystem timestamp reproducible on a clean build of the
// same revision, even when only the kernel has advanced. The IPC and kstat
// modules are also compiled into userspace, and protocol.rs feeds GENET/BWFM.
pub(super) fn payload_revision(root: &Path) -> Result<(String, u32)> {
    let value = pipeline::output(
        root,
        "git",
        &[
            "log",
            "-1",
            "--format=%H:%ct",
            "HEAD",
            "--",
            ".cargo",
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            "Makefile",
            "addons",
            "boot",
            "crates",
            "docs/man1",
            "docs/man2",
            "docs/man8",
            "etc",
            "libc",
            "profiles",
            "proprietary",
            "rootfs",
            "scripts",
            "tests/brush/bash-compat.sh",
            "tests/fixtures",
            "tests/libc",
            "toolchain",
            "tools/libc-world",
            "tools/ufs-inject",
            "userland",
            "vendor",
            "xtask",
            "kernel/src/ipc/model.rs",
            "kernel/src/ipc/protocol.rs",
            "kernel/src/kstat",
            ":(exclude)crates/raven-kmem/src",
            ":(exclude)crates/raven-vmem/src",
            ":(exclude)crates/raven-handles/src",
            ":(exclude)crates/raven-sched-core/src",
            ":(exclude)crates/raven-vma/src",
            ":(exclude)crates/raven-ipiq/src",
            ":(exclude)crates/raven-usercopy/src",
            ":(exclude)crates/raven-rmm/src",
        ],
    )?;
    let (revision, epoch) = value.split_once(':').context("missing payload revision")?;
    Ok((revision.into(), epoch.parse()?))
}

#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct Stamp {
    key: String,
    outputs: BTreeMap<PathBuf, String>,
}

impl Stamp {
    fn capture(key: &str, paths: &[PathBuf]) -> Result<Self> {
        ensure!(!paths.is_empty(), "empty output set");
        let mut outputs = BTreeMap::new();
        for path in paths {
            ensure!(
                path.symlink_metadata()?.is_file(),
                "invalid cached output {}",
                path.display()
            );
            outputs.insert(path.clone(), digest(&fs::read(path)?));
        }
        Ok(Self {
            key: key.into(),
            outputs,
        })
    }

    pub(super) fn matches(stamp: &Path, key: &str, paths: &[PathBuf]) -> bool {
        let Some(saved) = fs::read(stamp)
            .ok()
            .and_then(|b| serde_json::from_slice::<Self>(&b).ok())
        else {
            return false;
        };
        saved.key == key && Self::capture(key, paths).is_ok_and(|actual| actual == saved)
    }

    pub(super) fn save(stamp: &Path, key: &str, paths: &[PathBuf]) -> Result<()> {
        let data = Self::capture(key, paths)?;
        let tmp =
            tempfile::NamedTempFile::new_in(stamp.parent().context("missing stamp directory")?)?;
        serde_json::to_writer(tmp.as_file(), &data)?;
        tmp.persist(stamp)?;
        Ok(())
    }
}

pub(super) fn filesystems(work: &Path, p: &Profile) -> [PathBuf; 2] {
    let stage = work.join("src/build").join(&p.architecture);
    [stage.join("initfs.img"), stage.join("rootfs.ufs")]
}

// Keep the clock seed independent of UFS-only commits. This timestamp is
// never a freshness proof: the stamp below includes the actual built bytes.
pub(super) fn bootstrap_epoch(root: &Path, name: &str) -> Result<u32> {
    use crate::profiles::Profile;
    let profile = Profile::load_relaxed(root, name)?;
    let mut paths = Profile::definition_files(root, name)?;
    for path in paths.clone() {
        let target = root.join(path).canonicalize()?;
        paths.insert(target.strip_prefix(root)?.to_string_lossy().into_owned());
    }
    for file in &profile.initfs.files {
        if !file.generated {
            paths.insert(file.src.clone());
        }
    }
    let mut args = vec![
        "log",
        "-1",
        "--format=%ct",
        "HEAD",
        "--",
        "userland/init",
        "userland/rt",
        "libc",
        "crates/raven-initfs",
        "xtask/src/initfs.rs",
    ];
    args.extend(paths.iter().map(String::as_str));
    Ok(pipeline::output(root, "git", &args)?.parse()?)
}

/// Cargo and the native recipes have refreshed the full payload. Fingerprint
/// only what the sibling profile packs, including modes and generated drivers.
pub(crate) fn bootstrap(
    root: &Path,
    arch: crate::build::Arch,
    profile: &crate::profiles::Profile,
    epoch: u64,
) -> Result<Native> {
    use crate::build::{Component, artifact_path};
    use crate::initfs::{dynamic_stage_files, source_path};
    let mut entries = BTreeMap::new();
    for program in &profile.initfs.programs {
        let path = artifact_path(root, arch, Component::User, &program.package);
        entries.insert(
            program.path.as_str(),
            (program.mode, digest(&fs::read(path)?)),
        );
    }
    for file in &profile.initfs.files {
        let path = source_path(root, arch, &file.src);
        entries.insert(file.path.as_str(), (file.mode, digest(&fs::read(path)?)));
    }
    for (path, src) in dynamic_stage_files(arch, profile.initfs.dynamic) {
        entries.insert(path, (0o755, digest(&fs::read(root.join(src))?)));
    }
    Native::new(
        root,
        "bootstrap",
        &digest(&serde_json::to_vec(&(arch.as_str(), epoch, entries))?),
        vec![root.join("build").join(arch.as_str()).join("initfs.img")],
    )
}

// A native recipe is current only if *all* its staged files still match.
// Paths come from the selected profile, never from a previous stamp.
pub(crate) struct Native {
    stamp: PathBuf,
    key: String,
    pub(crate) outputs: Vec<PathBuf>,
}

impl Native {
    pub(super) fn new(root: &Path, name: &str, key: &str, outputs: Vec<PathBuf>) -> Result<Self> {
        let build = root.join("build");
        let dir = build.join(".native");
        pipeline::directory(&dir)?;
        for path in &outputs {
            let relative = path.strip_prefix(&build)?;
            ensure!(
                relative
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
                "invalid staged path {}",
                path.display()
            );
            let mut parent = build.clone();
            for part in relative.parent().context("missing output parent")? {
                parent.push(part);
                ensure!(
                    !parent.is_symlink(),
                    "symlink in staging {}",
                    parent.display()
                );
            }
        }
        Ok(Self {
            stamp: dir.join(name),
            key: key.into(),
            outputs,
        })
    }

    pub(crate) fn current(&self) -> bool {
        Stamp::matches(&self.stamp, &self.key, &self.outputs)
    }

    pub(super) fn discard(&self) -> Result<()> {
        for path in std::iter::once(&self.stamp).chain(&self.outputs) {
            if path.is_symlink() || path.try_exists()? {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    pub(crate) fn record(&self) -> Result<()> {
        Stamp::save(&self.stamp, &self.key, &self.outputs)
    }
}

fn revision(root: &Path, paths: &[&str]) -> Result<String> {
    let mut args = vec!["log", "-1", "--format=%H", "HEAD", "--"];
    args.extend(paths);
    let rev = pipeline::output(root, "git", &args)?;
    ensure!(!rev.is_empty(), "missing native inputs {paths:?}");
    Ok(rev)
}

// The driver manifest identifies the host files that built it. A new kernel
// commit must not change this field in an otherwise identical clean build.
pub(crate) fn driver_revision(root: &Path, driver: &str) -> Result<String> {
    let mut paths = vec![
        "addons/drivers/rump",
        "crates/raven-abi/src/syscall.rs",
        "kernel/src/ipc/protocol.rs",
        "crates/raven-proto-net/src/ring.rs",
    ];
    if driver == "vcaudio" {
        paths.extend([
            "crates/raven-abi",
            "crates/raven-proto-audio",
            "crates/raven-scheme",
            "crates/raven-proto-fs",
            "crates/raven-pager",
            "crates/raven-ipc",
        ]);
    }
    if driver == "bwfm" {
        paths.extend([
            "addons/wpa",
            "crates/raven-abi",
            "crates/raven-pi4",
            "crates/raven-fdt-lite",
        ]);
    }
    revision(root, &paths)
}

pub(crate) fn worker(root: &Path) -> bool {
    std::env::var_os("RAVEN_STD_ROOT").as_deref() == Some(root.as_os_str())
        && std::env::var_os("RAVEN_SD_REUSE").is_some()
}

pub(super) fn prepare(
    root: &Path,
    p: &Profile,
    inputs: &[Input],
    tools: &str,
) -> Result<Vec<Native>> {
    let profile = crate::profiles::Profile::load_relaxed(root, &p.payload)?;
    let arch = &p.architecture;
    let stage = root.join("build").join(arch);
    // Include shared Rust sources compiled into the C runtime, in addition to
    // the libc builder's internal source and loader stamps.
    let libc = revision(
        root,
        &[
            "libc",
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".cargo",
            "toolchain",
            "xtask/src/libc*.rs",
            "kernel/src/ipc/protocol.rs",
            "kernel/src/ipc/model.rs",
            "crates/raven-abi",
            "crates/raven-elf",
            "crates/raven-initfs",
            "crates/raven-ipc",
            "crates/raven-pager",
            "crates/raven-proto-fs",
            "crates/raven-proto-net",
            "crates/raven-proto-svc",
            "crates/raven-proto-tty",
            "crates/raven-scheme",
            "crates/raven-spawn",
            "crates/raven-tty-core",
            "crates/raven-prng",
            "crates/raven-linux-abi",
        ],
    )?;
    let sysroot = format!("{tools}:{libc}");
    let mut groups = vec![Native::new(
        root,
        "libc",
        &sysroot,
        [
            "libc.a",
            "crt1.o",
            "Scrt1.o",
            "crti.o",
            "crtn.o",
            "rcrt1.o",
            "libc.so.1",
            "ld-elf.so.1",
            "libc.stamp",
            "libc-dso.stamp",
            "loader-manifest.toml",
            "sysroot/usr/lib/libc.a",
            "sysroot/lib/libc.so.1",
            "sysroot/libexec/ld-elf.so.1",
        ]
        .map(|path| stage.join(path))
        .into(),
    )?];
    let pins = |prefix: &str| -> Result<String> {
        Ok(digest(&serde_json::to_vec(
            &inputs
                .iter()
                .filter(|i| i.path.starts_with(prefix))
                .collect::<Vec<_>>(),
        )?))
    };
    let tls = revision(root, &["addons/tls", "xtask/src/addons.rs"])?;
    let drivers = pins("netbsd/")?;
    let recipes = [
        ("tls", format!("tls/{arch}/"), tls.clone()),
        (
            "ssh",
            format!("ssh/{arch}/"),
            format!("{}:{tls}", revision(root, &["addons/ssh"])?),
        ),
        (
            "openrsync",
            format!("filetransfer/{arch}/"),
            format!(
                "{}:{}",
                revision(root, &["tools/libc-world", "xtask/src/addons.rs"])?,
                pins("world/")?
            ),
        ),
        (
            "genet",
            format!("rump-host-{arch}-genet-dynamic/"),
            format!("{}:{drivers}", driver_revision(root, "genet")?),
        ),
        (
            "vcaudio",
            format!("rump-host-{arch}-vcaudio-dynamic/"),
            format!("{}:{drivers}", driver_revision(root, "vcaudio")?),
        ),
        (
            "bwfm",
            format!("rump-host-{arch}-bwfm-dynamic/"),
            format!("{}:{drivers}", driver_revision(root, "bwfm")?),
        ),
        (
            "fixtures",
            "fixtures/pi4-release/".into(),
            revision(
                root,
                &[
                    "tests/fixtures/pi4-release",
                    "tests/fixtures/pi4-platd/pi4-platd.dtb.hex",
                ],
            )?,
        ),
    ];
    for (name, prefix, source) in recipes {
        let prefix = format!("build/{prefix}");
        let files: Vec<_> = profile
            .initfs
            .files
            .iter()
            .map(|f| f.src.replace("{arch}", arch))
            .filter(|s| s.starts_with(&prefix))
            .map(|s| root.join(s))
            .collect();
        if !files.is_empty() {
            groups.push(Native::new(
                root,
                name,
                &format!(
                    "{}:{source}",
                    if name == "fixtures" { tools } else { &sysroot }
                ),
                files,
            )?);
        }
    }
    for group in &groups {
        if !group.current() {
            group.discard()?;
        }
    }
    Ok(groups)
}

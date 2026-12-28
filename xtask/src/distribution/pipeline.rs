// SPDX-License-Identifier: BSD-3-Clause
//! Keep the existing component builders' relative build/ and target/ paths private.
use super::*;
use std::{
    fs::File,
    io::{BufRead, BufReader, Write},
    time::Instant,
};

// Cargo incorporates absolute paths of dependencies outside a nested workspace
// into the crate disambiguator, even when rustc remaps all source locations.
// Only change the target disambiguator. Leave Cargo's artifact filenames,
// fingerprints, host tools and proc macros alone.
pub(super) fn normalize_metadata(args: &mut [String], root: &Path, manifest: &Path) -> Result<()> {
    if !args.windows(2).any(|a| {
        a[0] == "--target"
            && matches!(
                a[1].as_str(),
                "aarch64-unknown-ravenbsd" | "aarch64-unknown-none-softfloat"
            )
    }) {
        return Ok(());
    }
    let Some(index) = args
        .windows(2)
        .position(|a| a[0] == "-C" && a[1].starts_with("metadata="))
    else {
        return Ok(());
    };
    let source = if let Ok(rel) = manifest.strip_prefix(root) {
        format!("tree:{}", rel.display())
    } else {
        let cargo = std::env::var("RAVEN_REMAP_CARGO")?;
        format!(
            "cargo:{}",
            manifest
                .strip_prefix(cargo)
                .context("untracked external Cargo source")?
                .display()
        )
    };
    let mut identity = vec![source];
    for pair in args.windows(2) {
        if matches!(
            pair[0].as_str(),
            "--crate-name" | "--crate-type" | "--cfg" | "--target"
        ) {
            identity.extend_from_slice(pair);
        }
    }
    args[index + 1] = format!(
        "metadata={}",
        &digest(&serde_json::to_vec(&identity)?)[..16]
    );
    Ok(())
}

pub(crate) fn compiler(args: &[String]) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let (rustc, args) = args.split_first().context("missing rustc")?;
    let mut args = args.to_vec();
    if let Some(dir) = std::env::var_os("CARGO_MANIFEST_DIR") {
        normalize_metadata(
            &mut args,
            Path::new(&std::env::var_os("RAVEN_STD_ROOT").context("missing checkout")?),
            Path::new(&dir),
        )?;
    }
    Err(Command::new(rustc).args(args).exec().into())
}

pub(super) fn directory(path: &Path) -> Result<()> {
    if !path.try_exists()? {
        fs::create_dir(path)?;
    }
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "refusing shared or symlinked output {}",
        path.display()
    );
    Ok(())
}

pub(super) fn lock(build: &Path, name: &str) -> Result<File> {
    let file = File::options()
        .create(true)
        .append(true)
        .open(build.join(format!(".{name}.lock")))?;
    file.try_lock()
        .with_context(|| format!("another {name} operation is running"))?;
    Ok(file)
}

pub(super) fn output(root: &Path, program: &str, args: &[&str]) -> Result<String> {
    let result = Command::new(program)
        .args(args)
        .current_dir(root)
        .output()
        .with_context(|| format!("run {program} {args:?}"))?;
    ensure!(
        result.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

// Only used to migrate an older workspace with no native stamps. Cargo tracks
// its own compiler, flags and input fingerprints, including the libc targets.
pub(super) fn invalidate(checkout: &Path) -> Result<()> {
    let build = checkout.join("build");
    directory(&build)?;
    for entry in fs::read_dir(build)? {
        let entry = entry?;
        if entry.file_name() == "cargo" {
            directory(&entry.path())?;
        } else if entry.file_name() == "aarch64" && entry.file_type()?.is_dir() {
            for child in fs::read_dir(entry.path())? {
                let child = child?;
                if child.file_name() == "cargo" {
                    directory(&child.path())?;
                } else if child.file_type()?.is_dir() {
                    fs::remove_dir_all(child.path())?;
                } else {
                    fs::remove_file(child.path())?;
                }
            }
        } else if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

pub(super) struct BuildInputs<'a> {
    pub epoch: u32,
    pub boot_epoch: u32,
    pub key: &'a str,
    pub tools: &'a str,
}

pub(super) fn build(
    root: &Path,
    work: &Path,
    p: &Profile,
    inputs: &[Input],
    lock: &File,
    state: &BuildInputs<'_>,
) -> Result<bool> {
    let start = Instant::now();
    let head = crate::repo::head_info(root)?;
    ensure!(!head.dirty, "release images require a clean Git checkout");
    let revision = output(root, "git", &["rev-parse", "HEAD"])?;
    let jobs = std::env::var("JOBS").unwrap_or_else(|_| {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .to_string()
    });
    ensure!(
        jobs.parse::<usize>().is_ok_and(|j| j > 0),
        "JOBS must be a positive integer"
    );
    println!(
        "[0s] {} {} at {} ({jobs} jobs)",
        p.platform, p.architecture, revision
    );
    for (tool, args) in [
        ("rustc", &["+ravenbsd", "--version"][..]),
        ("clang", &["--version"]),
        ("llvm-ar", &["--version"]),
        ("perl", &["-v"]),
        ("make", &["--version"]),
        ("python3", &["--version"]),
        ("openssl", &["version"]),
    ] {
        output(root, tool, args)?;
    }
    let cache = root.join("build/sources");
    directory(work)?;
    let checkout = work.join("src");
    // A private local checkout keeps all existing relative paths intact, including
    // native makefiles. Reuse Cargo fingerprints only in the same source tree.
    if checkout.exists() {
        directory(&checkout)?;
        if !checkout.join(".git").is_dir() || crate::repo::head_info(&checkout)?.dirty {
            fs::remove_dir_all(&checkout)?;
        } else if output(&checkout, "git", &["rev-parse", "HEAD"])? != revision {
            output(
                &checkout,
                "git",
                &["checkout", "--quiet", "--detach", &revision],
            )?;
        }
    }
    if !checkout.exists() {
        println!(
            "[{}s] Preparing private checkout",
            start.elapsed().as_secs()
        );
        output(
            root,
            "git",
            &[
                "clone",
                "--quiet",
                "--shared",
                "--no-checkout",
                ".",
                checkout.to_str().context("non-UTF8 path")?,
            ],
        )?;
        output(
            &checkout,
            "git",
            &["checkout", "--quiet", "--detach", &revision],
        )?;
    }
    let staging = checkout.join("build");
    directory(&staging)?;
    let reuse = incremental::Stamp::matches(
        &work.join("filesystems.json"),
        state.key,
        &incremental::filesystems(work, p),
    );
    if !reuse && !staging.join(".native").is_dir() {
        invalidate(&checkout)?;
    }
    let groups = if reuse {
        Vec::new()
    } else {
        incremental::prepare(&checkout, p, inputs, state.tools)?
    };
    let image = work.join("candidate.img");
    if image.try_exists()? {
        fs::remove_file(&image)?;
    }
    let exe = std::env::current_exe()?;
    let wrapper = work.join("raven-rustc");
    if wrapper.is_symlink() {
        fs::remove_file(&wrapper)?;
    }
    std::os::unix::fs::symlink(&exe, &wrapper)?;
    let mut cmd = Command::new(exe);
    // Keep the lock in the worker if the frontend is interrupted.
    cmd.stdin(lock.try_clone()?)
        .current_dir(&checkout)
        .args([
            "image",
            "--arch",
            &p.architecture,
            "--platform",
            &p.platform,
            "--profile",
            &p.payload,
            "--output",
        ])
        .arg(&image);
    for key in [
        "RAVEN_DTRACE_CLI_DIR",
        "RAVEN_BOOT_MODULE_POLICY",
        "RAVEN_BUILTINS",
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_TARGET_DIR",
        "MAKEFLAGS",
        "MFLAGS",
        "RAVEN_LIBC_DIR",
        "RAVEN_WPA_DIST",
        "UUCORE_TARGET_UTIL",
    ] {
        cmd.env_remove(key);
    }
    for key in ["JOBS", "CARGO_BUILD_JOBS", "TLS_JOBS", "SSH_JOBS"] {
        cmd.env(key, &jobs);
    }
    let cargo = std::env::var_os("CARGO_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".cargo")))
        .context("missing Cargo home")?;
    cmd.env("RAVEN_USER_RELEASE", "1")
        .env("RUSTC_WRAPPER", wrapper)
        .env("RAVEN_STD_ROOT", &checkout)
        .env("RAVEN_REMAP_CARGO", cargo.canonicalize()?)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("TZ", "UTC")
        .env("SOURCE_DATE_EPOCH", state.epoch.to_string())
        .env("RAVEN_BOOT_EPOCH", state.boot_epoch.to_string())
        .env("RAVEN_SD_REUSE", if reuse { "1" } else { "0" })
        .env("RAVEN_WORLD_TARBALLS", cache.join("world"))
        .env("CARGO_TARGET_DIR", checkout.join("target"))
        .env("VERBOSE", "1");
    if p.payload == crate::rootfs::RADIO_PROFILE {
        cmd.env(
            "RAVEN_RPI_BSP",
            std::env::var_os("RAVEN_RPI_BSP")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| root.join("../ravenbsd-rpi"))
                .canonicalize()?,
        );
    }
    for input in inputs {
        let path = cache.join(&input.path);
        if input.path.starts_with("netbsd/") {
            cmd.env("RAVEN_NETBSD", cache.join("netbsd").join(&input.revision))
                .env("RAVEN_NETBSD_REV", &input.revision);
            // Only expose pinned hostap files to the C include search.
            if !reuse && let Some((_, relative)) = input.path.split_once("/external/bsd/wpa/dist/")
            {
                let dist = checkout.join("build/wpa-dist");
                let destination = dist.join(relative);
                fs::create_dir_all(destination.parent().context("missing WPA directory")?)?;
                if !destination.is_file() || digest(&fs::read(&destination)?) != input.sha256 {
                    fs::copy(path, destination)?;
                }
                cmd.env("RAVEN_WPA_DIST", dist);
            }
        } else if input.path.starts_with("rpi-firmware/") {
            cmd.env(
                "RAVEN_RPI_FIRMWARE",
                cache
                    .join("rpi-firmware")
                    .join(&input.revision)
                    .join("boot"),
            );
        } else if input.path.starts_with("ca/") {
            cmd.env("TLS_CA_BUNDLE", path);
        }
    }
    let log = work.join("build.log");
    println!(
        "[{}s] Building {} (log: {})",
        start.elapsed().as_secs(),
        p.payload,
        log.display()
    );
    let mut file = File::create(&log)?;
    writeln!(file, "{cmd:?}")?;
    let (reader, writer) = std::io::pipe()?;
    let mut child = cmd.stdout(writer.try_clone()?).stderr(writer).spawn()?;
    drop(cmd);
    let mut recent = std::collections::VecDeque::new();
    for line in BufReader::new(reader).lines() {
        let line = line?;
        writeln!(file, "{line}")?;
        let text = line.trim_start();
        if text.starts_with("==>")
            || text.starts_with("Compiling ")
            || text.starts_with("Finished ")
            || text.starts_with("error")
        {
            println!("[{}s] {}", start.elapsed().as_secs(), text);
        }
        if recent.len() == 16 {
            recent.pop_front();
        }
        recent.push_back(line);
    }
    if !child.wait()?.success() {
        for line in recent {
            eprintln!("{line}");
        }
        bail!("{} failed; see {}", p.payload, log.display());
    }
    ensure!(
        image.symlink_metadata()?.is_file(),
        "candidate is not a regular file"
    );
    for group in groups {
        group.record()?;
    }
    println!(
        "[{}s] Candidate {}",
        start.elapsed().as_secs(),
        image.display()
    );
    Ok(reuse)
}

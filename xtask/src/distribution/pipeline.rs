// SPDX-License-Identifier: BSD-3-Clause
//! Keep the existing component builders' relative build/ and target/ paths private.
use super::*;
use std::{
    fs::File,
    io::{BufRead, BufReader, Write},
    time::Instant,
};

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

// Native outputs may come from an interrupted link, an older toolchain or a
// different epoch. Cargo tracks its own compiler, flags and input fingerprints.
pub(super) fn invalidate(checkout: &Path) -> Result<()> {
    let build = checkout.join("build");
    directory(&build)?;
    for entry in fs::read_dir(build)? {
        let entry = entry?;
        if entry.file_name() == "cargo" {
            directory(&entry.path())?;
        } else if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

pub(super) fn build(
    root: &Path,
    work: &Path,
    p: &Profile,
    inputs: &[Input],
    lock: &File,
) -> Result<()> {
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
    let epoch = std::env::var("SOURCE_DATE_EPOCH").unwrap_or_else(|_| head.epoch.to_string());
    ensure!(epoch.parse::<u32>().is_ok(), "invalid SOURCE_DATE_EPOCH");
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
    invalidate(&checkout)?;
    let image = work.join("candidate.img");
    if image.try_exists()? {
        fs::remove_file(&image)?;
    }
    let mut cmd = Command::new(std::env::current_exe()?);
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
        .env("RAVEN_REMAP_CARGO", cargo.canonicalize()?)
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .env("SOURCE_DATE_EPOCH", epoch)
        .env("RAVEN_WORLD_TARBALLS", cache.join("world"))
        .env("CARGO_TARGET_DIR", checkout.join("target"))
        .env("VERBOSE", "1");
    for input in inputs {
        let path = cache.join(&input.path);
        if input.path.starts_with("netbsd/") {
            cmd.env("RAVEN_NETBSD", cache.join("netbsd").join(&input.revision))
                .env("RAVEN_NETBSD_REV", &input.revision);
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
    println!(
        "[{}s] Candidate {}",
        start.elapsed().as_secs(),
        image.display()
    );
    Ok(())
}

// SPDX-License-Identifier: BSD-3-Clause
//! Interactive Linux raw image writer.

mod linux;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, IsTerminal, Read, Seek, Write},
    path::Path,
    time::{Duration, Instant},
};

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn layout_matches(parts: &[raven_proto_block::gpt::Partition], layout: &serde_json::Value) -> bool {
    layout.as_array().is_some_and(|rows| {
        rows.len() == parts.len()
            && rows.iter().zip(parts).all(|(row, p)| {
                row["index"] == p.index
                    && row["name"] == p.name
                    && row["start_lba"] == p.start_lba
                    && row["sectors"] == p.sectors()
            })
    })
}

fn validate(bytes: &[u8], expected: &str, layout: &serde_json::Value) -> Result<()> {
    ensure!(hash(bytes) == expected, "image SHA-256 mismatch");
    let gpt = raven_proto_block::gpt::scan(bytes)
        .map_err(|e| anyhow::anyhow!("invalid image GPT: {e:?}"))?;
    let [boot, root] = gpt.partitions.as_slice() else {
        bail!("expected BOOT and ROOT")
    };
    ensure!(
        gpt.noncanonical_backup_lba.is_none()
            && layout_matches(&gpt.partitions, layout)
            && bytes[584..592] == 2u64.to_le_bytes()
            && bytes[1024..1040]
                == [
                    0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0, 0xa0, 0xc9,
                    0x3e, 0xc9, 0x3b
                ]
            && bytes[1152..1168]
                == [
                    0xb6, 0x7c, 0x6e, 0x51, 0xcf, 0x6e, 0xd6, 0x11, 0x8f, 0xf8, 0, 2, 0x2d, 9,
                    0x71, 0x2b
                ]
            && boot.index == 1
            && root.index == 2
            && boot.name == "BOOT"
            && root.name == "ROOT"
            && boot.last_lba < root.start_lba,
        "invalid published image layout"
    );
    let boot = boot.start_lba as usize * 512;
    let root = root.start_lba as usize * 512;
    ensure!(
        bytes.get(boot + 82..boot + 90) == Some(b"FAT32   ")
            && bytes.get(root + 9564..root + 9568) == Some(&0x19540119_u32.to_le_bytes()),
        "expected FAT32 and UFS2"
    );
    Ok(())
}

fn load(path: &Path, verbose: bool, verify_only: bool) -> Result<Vec<u8>> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("image filename")?;
    let sum = path.with_file_name(format!("{name}.sha256"));
    let manifest = path.with_extension("manifest.json");
    for file in [path, &sum, &manifest] {
        ensure!(
            file.metadata()
                .with_context(|| format!("required file {}", file.display()))?
                .is_file(),
            "expected regular image and metadata files"
        );
    }
    let info: serde_json::Value = serde_json::from_slice(&fs::read(manifest)?)?;
    let sha = info["sha256"].as_str().context("manifest missing sha256")?;
    ensure!(
        info["verification"] == "passed"
            && info["dirty"] == false
            && matches!(info["profile"].as_str(), Some("pi4" | "rpi4-0.1-release"))
            && info["platform"] == "pi4"
            && info["architecture"] == "aarch64",
        "unsupported or unverified distribution"
    );
    ensure!(
        fs::read_to_string(sum)? == format!("{sha}  {name}\n"),
        "checksum file and manifest disagree"
    );
    let mut file = fs::File::open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && info["size"] == meta.len() && meta.len() <= 1024 * 1024 * 1024,
        "wrong image size (maximum 1 GiB)"
    );
    // Keep an immutable verified snapshot, including if a new release is published mid-write.
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(meta.len() + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == meta.len(),
        "image changed while reading"
    );
    validate(&bytes, sha, &info["partitions"])?;
    println!("Verified image: {name:?}");
    if verbose {
        println!(
            "RavenBSD {} / {} / {} · {} bytes",
            info["version"],
            info["platform"],
            info["profile"],
            bytes.len()
        );
    }
    if verbose || verify_only {
        println!("SHA-256: {sha}");
    }
    Ok(bytes)
}

fn transfer<D: Read + Write + Seek>(
    disk: &mut D,
    bytes: &[u8],
    capacity: u64,
    check: impl Fn(&D) -> Result<()>,
    sync: impl Fn(&mut D) -> Result<()>,
) -> Result<()> {
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= capacity,
        "insufficient destination capacity"
    );
    let mut buffer = vec![0; 1024 * 1024];
    for reading in [false, true] {
        let label = if reading { "Verifying" } else { "Writing" };
        let start = Instant::now();
        let mut last = start;
        let mut done = 0usize;
        disk.rewind()?;
        for chunk in bytes.chunks(buffer.len()) {
            check(disk)?;
            if reading {
                let part = &mut buffer[..chunk.len()];
                disk.read_exact(part).context("read-back failed")?;
                ensure!(part == chunk, "read-back mismatch at offset {done}");
            } else {
                ensure!(
                    disk.write(chunk).context("write failed")? == chunk.len(),
                    "short write at offset {done}"
                );
            }
            done += chunk.len();
            if last.elapsed() >= Duration::from_millis(250) || done == bytes.len() {
                let speed = done as f64 / start.elapsed().as_secs_f64().max(0.001);
                eprint!(
                    "\r{label}: {:3}%  {:.1} MiB/s  ETA {:.0}s     ",
                    100 * done / bytes.len(),
                    speed / 1048576.,
                    (bytes.len() - done) as f64 / speed
                );
                last = Instant::now();
            }
        }
        eprintln!();
        check(disk)?;
        if !reading {
            disk.flush()?;
            sync(disk).context("media flush failed")?;
        }
    }
    Ok(())
}

fn prompt(text: &str) -> Result<String> {
    // SAFETY: these queries take only process and terminal descriptors.
    let foreground = unsafe {
        let group = libc::getpgrp();
        libc::tcgetpgrp(0) == group
            && libc::tcgetpgrp(1) == group
            && libc::tcgetsid(0) == libc::getsid(0)
    };
    ensure!(foreground, "foreground controlling terminal required");
    print!("{text}");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line)
}

fn flash(image: &[u8], verbose: bool) -> Result<()> {
    ensure!(
        io::stdin().is_terminal()
            && io::stdout().is_terminal()
            && fs::File::open("/dev/tty")?.is_terminal(),
        "interactive controlling terminal required"
    );
    let cards = linux::discover(verbose, image.len() as u64)?;
    ensure!(!cards.is_empty(), "no eligible SD cards for this image");
    println!("Warning: the selected card will be unmounted and erased.");
    let input = prompt("Type the exact device path to write, or press Enter to cancel: ")?;
    let Some(selected) = linux::destination(&input, &cards)? else {
        println!("Cancelled.");
        return Ok(());
    };
    // Reinspect the original selection under exclusive access before transfer.
    let mut disk = selected.exclusive()?;
    transfer(
        &mut disk,
        image,
        selected.capacity,
        |fd| selected.check(fd),
        |file| linux::flush(file),
    )?;
    drop(disk);
    println!(
        "All writes flushed and all {} bytes verified. Remove the card safely before booting.",
        image.len()
    );
    Ok(())
}

fn take_verbose(args: &mut Vec<String>) -> bool {
    let Some(index) = args.iter().position(|arg| arg == "--verbose") else {
        return false;
    };
    args.remove(index);
    true
}

fn main() -> Result<()> {
    let mut args: Vec<_> = std::env::args().skip(1).collect();
    let verbose = take_verbose(&mut args);
    match args.as_slice() {
        [arg] if arg == "list" => {
            if linux::discover(verbose, 0)?.is_empty() {
                println!("No eligible removable SD cards.");
            }
        }
        [cmd, file] if cmd == "verify" && !file.starts_with('-') => {
            load(Path::new(file), verbose, true)?;
        }
        [file] if file != "verify" && !file.starts_with('-') => {
            flash(&load(Path::new(file), verbose, false)?, verbose)?
        }
        _ => bail!("usage: raven-flash [--verbose] list | verify IMAGE | IMAGE"),
    }
    Ok(())
}

#[cfg(test)]
#[path = "main_ut.rs"]
mod tests;

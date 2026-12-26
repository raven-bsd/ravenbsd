// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Synthetic controller and launcher. Only the launcher outlives each
//! service process. Each trusted child gets a fresh one-use pipe.
use alloc::{format, string::String};
use pi4_radio::{
    bonds::{FileSlot, ProtectedBonds, Record},
    keyboard::{Bonds, KeyboardService},
    storage::{Slot, receive},
};
use raven_abi::errno::Errno;
use raven_initfs::Initfs;
use raven_pi4::bluetooth::Error;
use raven_proto_fs::{O_CREAT, O_EXCL, O_RDONLY, O_WRONLY};
use raven_rt::{
    fs, pipe, println, proc,
    spawn::{RtSys, SpawnFd, SpawnOptions, spawn_with_fdmap},
    stdio, sys,
};
use zeroize::Zeroizing;

const DIR: &str = "/root/bt-keys";
const FILE: &str = "/root/bt-keys/keyboard";
const PROGRAM: &str = "/usr/libexec/fsd-ufs-rw-probe";
const PEER: [u8; 6] = [2, 1, 2, 3, 4, 5];
const REQUEST: &[u8] = &[4, 0x17, 6, 2, 1, 2, 3, 4, 5];
const FD: i32 = 3;

fn launch(initfs: &Initfs<'_>, role: &str, key: Option<&[u8]>) -> Result<(), String> {
    let program = if role.starts_with("profile-") {
        "/usr/libexec/wlan-worker"
    } else {
        PROGRAM
    };
    let pipe = if let Some(key) = key {
        let (reader, writer) = pipe::pipe().map_err(|e| format!("pipe: {e:?}"))?;
        let sent = sys::write(writer, key);
        let closed = sys::handle_close(writer);
        if sent != Ok(key.len()) || closed.is_err() {
            let _ = sys::handle_close(reader);
            return Err("key delivery".into());
        }
        Some(SpawnFd {
            fd: FD,
            handle: reader.0,
            kind: 4,
            status: 0,
            event: 0,
        })
    } else {
        None
    };
    let child = spawn_with_fdmap(
        initfs,
        program,
        &SpawnOptions {
            args: &[program, role],
            env: &[],
        },
        b"/",
        pipe.as_slice(),
        &mut RtSys,
    );
    if let Some(read) = pipe {
        sys::handle_close(raven_abi::types::Handle(read.handle))
            .map_err(|e| format!("close reader: {e:?}"))?;
    }
    let child = child.map_err(|e| format!("spawn {role}: {e:?}"))?;
    let result = sys::proc_wait(child);
    sys::handle_close(child).map_err(|e| format!("close child: {e:?}"))?;
    if result != Ok(0) {
        return Err(format!("worker {role}: {result:?}"));
    }
    Ok(())
}

pub fn exercise(mut remount: impl FnMut() -> Result<(), String>) -> Result<(), String> {
    let image = raven_rt::map_initfs().map_err(|e| format!("initfs: {e:?}"))?;
    let initfs = Initfs::parse_unchecked(image).map_err(|e| format!("parse: {e:?}"))?;
    let mut key = Zeroizing::new([0; 32]);
    if sys::getrandom_nonblock(&mut key[..]) != Ok(key.len()) {
        return Err("entropy".into());
    }
    fs::mkdir(DIR, 0o700).map_err(|e| format!("bond mkdir: {e:?}"))?;
    // Simulate a previous writer interrupted before atomic publication.
    let staging = "/root/bt-keys/keyboard.new";
    fs::open(staging, O_WRONLY | O_CREAT | O_EXCL)
        .and_then(fs::File::close)
        .map_err(|e| format!("stage: {e:?}"))?;
    launch(&initfs, "failed-store", Some(&key[..]))?;
    fs::unlink(staging).map_err(|e| format!("clear test stage: {e:?}"))?;
    println!("bt-bonds: failed commit blocked input and duplicate key");
    launch(&initfs, "pair", Some(&key[..]))?;
    println!("bt-bonds: sealed UFS record committed");
    remount()?;
    launch(&initfs, "denied", None)?;
    println!("bt-bonds: unprivileged access denied");
    launch(&initfs, "faults", Some(&key[..]))?;
    println!("bt-bonds: wrong key and storage faults rejected");
    launch(&initfs, "restore", Some(&key[..]))?;
    println!("bt-bonds: fresh service restored bond after remount");
    launch(&initfs, "forget", Some(&key[..]))?;
    remount()?;
    launch(&initfs, "absent", Some(&key[..]))?;
    println!("bt-bonds: forget survived restart and remount");
    drop(key);
    exercise_wlan(&initfs, remount)
}

fn exercise_wlan(
    initfs: &Initfs<'_>,
    mut remount: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    const PASS: &[u8] = b"simulated-network";
    let mut key = Zeroizing::new([0; 32]);
    if sys::getrandom_nonblock(&mut key[..]) != Ok(key.len()) {
        return Err("entropy".into());
    }
    fs::mkdir("/root/wlan-keys", 0o700).map_err(|e| format!("WLAN mkdir: {e:?}"))?;
    let stage = "/root/wlan-keys/wlan.new";
    fs::open(stage, O_WRONLY | O_CREAT | O_EXCL)
        .and_then(fs::File::close)
        .map_err(|e| format!("WLAN stage: {e:?}"))?;
    let mut msg = Zeroizing::new([0; 96]);
    msg[..32].copy_from_slice(&key[..]);
    msg[32] = PASS.len() as u8;
    msg[33..33 + PASS.len()].copy_from_slice(PASS);
    launch(initfs, "profile-interrupted", Some(&msg[..]))?;
    fs::unlink(stage).map_err(|e| format!("WLAN stage unlink: {e:?}"))?;
    launch(initfs, "profile-invalid", None)?;
    launch(initfs, "profile-invalid", Some(&msg[..95]))?;
    launch(initfs, "profile-invalid", Some(&[1; 97]))?;
    println!("wlan-profile: interrupted commit and malformed delivery rejected");
    launch(initfs, "profile-create", Some(&msg[..]))?;
    drop(msg);
    println!("wlan-profile: encrypted UFS credential committed");
    remount()?;
    launch(initfs, "wlan-denied", None)?;
    let mut wrong = key.clone();
    wrong[0] ^= 1;
    launch(initfs, "profile-wrong", Some(&wrong[..]))?;
    drop(wrong);
    launch(initfs, "profile-faults", Some(&key[..]))?;
    println!("wlan-profile: access, key and record controls passed");
    launch(initfs, "profile-restore", Some(&key[..]))?;
    println!("wlan-profile: fresh service authenticated after remount");
    launch(initfs, "profile-forget", Some(&key[..]))?;
    remount()?;
    launch(initfs, "profile-absent", Some(&key[..]))?;
    println!("wlan-profile: forget survived restart and remount");
    Ok(())
}

fn denied(path: &str) -> Result<(), Error> {
    if stdio::inherited_fd(FD) != Ok(None) {
        return Err(Error::Identity);
    }
    proc::setresgid(65534).map_err(|_| Error::Transport)?;
    proc::setresuid(65534).map_err(|_| Error::Transport)?;
    if proc::credentials().map_err(|_| Error::Transport)?.euid != 65534
        || (path == FILE && FileSlot::new(DIR, "keyboard").is_ok())
        || !matches!(fs::open(path, O_RDONLY), Err(Errno::EACCES | Errno::EPERM))
        || !matches!(fs::open(path, O_WRONLY), Err(Errno::EACCES | Errno::EPERM))
        || !matches!(fs::unlink(path), Err(Errno::EACCES | Errno::EPERM))
    {
        return Err(Error::Identity);
    }
    Ok(())
}

fn controller(peer: [u8; 6], key: &[u8; 16]) -> Result<(), Error> {
    if peer != PEER || key != &[37; 16] {
        return Err(Error::Identity);
    }
    Ok(())
}

fn run(role: &str) -> Result<(), Error> {
    if role == "denied" {
        return denied(FILE);
    }
    if role == "wlan-denied" {
        return denied("/root/wlan-keys/wlan");
    }
    let key = receive::<32>(FD)?;
    let slot = FileSlot::new(DIR, "keyboard")?;
    if role == "faults" {
        let before = slot.read()?.ok_or(Error::Identity)?;
        let mut wrong = key.clone();
        wrong[0] ^= 1;
        let mut other = ProtectedBonds::new(FileSlot::new(DIR, "keyboard")?, wrong, controller);
        if other.reply(PEER).is_ok()
            || other.remove(PEER).is_ok()
            || other.store(PEER, &[1; 16]).is_ok()
        {
            return Err(Error::Identity);
        }
        // Exercise real UFS metadata and record length failures. Restore
        // only the original encrypted fixture bytes before the next child.
        fs::chmod(FILE, 0o644).map_err(|_| Error::Transport)?;
        if slot.read().is_ok() {
            return Err(Error::Identity);
        }
        fs::chmod(FILE, 0o600).map_err(|_| Error::Transport)?;
        fs::truncate(FILE, 1).map_err(|_| Error::Transport)?;
        let mut vault = ProtectedBonds::new(slot, key, controller);
        if vault.reply(PEER).is_ok()
            || vault.store(PEER, &[1; 16]).is_ok()
            || vault.remove(PEER).is_ok()
        {
            return Err(Error::Identity);
        }
        let mut f = fs::open(FILE, O_WRONLY).map_err(|_| Error::Transport)?;
        if f.write(&before) != Ok(size_of::<Record>()) {
            return Err(Error::Transport);
        }
        f.close().map_err(|_| Error::Transport)?;
        return vault.reply(PEER);
    }
    let mut keys = KeyboardService::new(ProtectedBonds::new(slot, key, controller));
    keys.approve(PEER)?;
    keys.connect(&[4, 3, 11, 0, 9, 0, 2, 1, 2, 3, 4, 5, 1, 0])?;
    match role {
        "pair" | "failed-store" => {
            keys.packet(&[4, 0x36, 7, 0, 2, 1, 2, 3, 4, 5])?;
            let mut notification = [37; 26];
            notification[..9].copy_from_slice(&[4, 0x18, 23, 2, 1, 2, 3, 4, 5]);
            notification[25] = 8;
            keys.packet(&notification)?;
            if role == "failed-store" {
                keys.packet(&[4, 6, 3, 0, 9, 0])?;
                if !matches!(keys.packet(&[4, 8, 4, 0, 9, 0, 1]), Err(Error::Transport))
                    || keys.packet(&notification).is_ok()
                    || keys.start_hid().is_ok()
                    || FileSlot::new(DIR, "keyboard")?.read()?.is_some()
                {
                    return Err(Error::Identity);
                }
                return Ok(());
            }
        }
        "restore" | "forget" => {
            keys.packet(REQUEST)?;
        }
        "absent" => {
            if FileSlot::new(DIR, "keyboard")?.read()?.is_some() || keys.packet(REQUEST).is_ok() {
                return Err(Error::Identity);
            }
        }
        _ => return Err(Error::Identity),
    }
    keys.packet(&[4, 6, 3, 0, 9, 0])?;
    keys.packet(&[4, 8, 4, 0, 9, 0, 1])?;
    if role == "absent" {
        if keys.start_hid().is_ok() {
            return Err(Error::Identity);
        }
    } else {
        keys.start_hid()?;
        if role == "forget" {
            keys.forget().1?;
            if keys.start_hid().is_ok() {
                return Err(Error::Identity);
            }
        }
    }
    Ok(())
}

pub fn worker(role: &str) -> i32 {
    match run(role) {
        Ok(()) => 0,
        Err(e) => {
            println!("bt-bonds: {role} failed: {e:?}");
            1
        }
    }
}

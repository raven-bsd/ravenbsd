// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Short-lived station workers for the UFS guest. The synthetic AP owns
//! its own credential. Only the provisioner receives a station passphrase.
use pi4_radio::storage::{FileSlot, Slot, receive};
use raven_rt::{fs, sys};
use raven_wpa::{
    credentials::{Network, RECORD_LEN},
    simulation::{AP, PASS, SSID, Wire},
};
use virtio_net::RING_REGION_LEN;

const DIR: &str = "/root/wlan-keys";
const FILE: &str = "/root/wlan-keys/wlan";
const FD: i32 = 3;
type Disk = FileSlot<RECORD_LEN>;

fn disk() -> Option<Disk> {
    Disk::new(DIR, "wlan").ok()
}

pub fn worker(role: &str) -> Option<()> {
    let slot = disk()?;
    if role == "profile-invalid" {
        return (receive::<96>(FD).is_err() && slot.read().ok()?.is_none()).then_some(());
    }
    if matches!(role, "profile-create" | "profile-interrupted") {
        let msg = receive::<96>(FD).ok()?;
        let result = Network::provision_message(slot, SSID, AP, msg);
        let saved = disk()?.read().ok()?;
        if role == "profile-interrupted" {
            return (result.is_err() && saved.is_none()).then_some(());
        }
        result.ok()?;
        let encrypted = saved?;
        return (!encrypted.windows(PASS.len()).any(|s| s == PASS)).then_some(());
    }
    let wrapping = receive::<32>(FD).ok()?;
    let mut profile = Network::new(slot, wrapping);
    match role {
        "profile-faults" => {
            let saved = disk()?.read().ok()??;
            if profile.forget(b"other", AP).is_ok() || profile.forget(SSID, [2; 6]).is_ok() {
                return None;
            }
            fs::chmod(FILE, 0o644).ok()?;
            if disk()?.read().is_ok() {
                return None;
            }
            fs::chmod(FILE, 0o600).ok()?;
            fs::truncate(FILE, 1).ok()?;
            if profile.forget(SSID, AP).is_ok() {
                return None;
            }
            let mut file = fs::open(FILE, raven_proto_fs::O_WRONLY).ok()?;
            if file.write(&saved).ok()? != RECORD_LEN {
                return None;
            }
            file.close().ok()?;
            (disk()?.read().ok()? == Some(saved)).then_some(())
        }
        "profile-forget" => profile.forget(SSID, AP).ok(),
        "profile-restore" | "profile-wrong" | "profile-absent" => {
            let mem = sys::memobj_create(RING_REGION_LEN).ok()?;
            let region = sys::map_shared_ring(mem, RING_REGION_LEN).ok()?;
            let mut wire = Wire::default();
            let station = wire.exercise_protected(&profile, region);
            if role == "profile-restore" {
                return station.ok()?.info().link.then_some(());
            }
            if station.is_ok() || disk()?.read().ok()?.is_some() != (role == "profile-wrong") {
                return None;
            }
            if role == "profile-wrong" && profile.forget(SSID, AP).is_ok() {
                return None;
            }
            Some(())
        }
        _ => None,
    }
}

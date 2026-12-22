// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::AP;
use crate::bonds::{ProtectedBonds, Record};
use crate::keyboard::{Bonds, KeyboardService};
use crate::storage::Slot;
use core::cell::Cell;
use raven_pi4::bluetooth::Error;
use zeroize::Zeroizing;

#[derive(Default)]
struct Disk {
    record: Cell<Option<Record>>,
    fault: Cell<Option<&'static str>>,
}
impl Slot<{ size_of::<Record>() }> for &Disk {
    fn read(&self) -> Result<Option<Record>, Error> {
        if self.fault.get() == Some("read") {
            return Err(Error::Transport);
        }
        Ok(self.record.get())
    }
    fn insert(&mut self, record: &Record) -> Result<(), Error> {
        if self.fault.get() == Some("insert") || self.record.get().is_some() {
            return Err(Error::Transport);
        }
        self.record.set(Some(*record));
        Ok(())
    }
    fn erase(&mut self) -> Result<(), Error> {
        if self.fault.get() == Some("erase") {
            return Err(Error::Transport);
        }
        self.record.set(None);
        Ok(())
    }
}
fn vault(disk: &Disk, key: u8) -> impl Bonds + '_ {
    ProtectedBonds::new(disk, Zeroizing::new([key; 32]), |addr, link| {
        if addr != AP || link != &[37; 16] {
            return Err(Error::Identity);
        }
        Ok(())
    })
}

#[test]
fn restart_requires_wrapping_key_and_matching_peer_and_forget_survives_restart() {
    let disk = Disk::default();
    assert!(!vault(&disk, 7).contains(AP).unwrap());
    vault(&disk, 7).store(AP, &[37; 16]).unwrap();
    let record = disk.record.get().unwrap();
    assert!(!record.windows(16).any(|s| s == [37; 16]));
    assert!(!record.windows(6).any(|s| s == AP));
    assert!(vault(&disk, 7).contains(AP).unwrap());
    vault(&disk, 7).reply(AP).unwrap();
    for (peer, key) in [(AP, 8), ([2; 6], 7)] {
        let mut denied = vault(&disk, key);
        assert!(denied.contains(peer).is_err());
        assert!(denied.reply(peer).is_err());
        assert!(denied.remove(peer).is_err());
        assert!(denied.store(peer, &[5; 16]).is_err());
    }
    assert!(vault(&disk, 7).store(AP, &[5; 16]).is_err());
    assert_eq!(disk.record.get(), Some(record));
    vault(&disk, 7).remove(AP).unwrap();
    assert!(!vault(&disk, 7).contains(AP).unwrap());
    assert!(vault(&disk, 7).reply(AP).is_err());
    vault(&disk, 7).store(AP, &[37; 16]).unwrap();
    assert_ne!(disk.record.get(), Some(record));
}

#[test]
fn unavailable_or_damaged_records_never_become_an_empty_slot() {
    let disk = Disk::default();
    for fault in ["read", "insert"] {
        disk.fault.set(Some(fault));
        assert!(vault(&disk, 7).store(AP, &[37; 16]).is_err());
        assert!(disk.record.get().is_none());
    }
    disk.fault.set(None);
    vault(&disk, 7).store(AP, &[37; 16]).unwrap();
    let saved = disk.record.get().unwrap();
    for i in [0, 23, 24, saved.len() - 1] {
        let mut bad = saved;
        bad[i] ^= 1;
        disk.record.set(Some(bad));
        assert!(vault(&disk, 7).contains(AP).is_err());
        assert!(vault(&disk, 7).reply(AP).is_err());
        assert!(vault(&disk, 7).remove(AP).is_err());
        assert!(vault(&disk, 7).store(AP, &[37; 16]).is_err());
    }
    disk.record.set(Some(saved));
    disk.fault.set(Some("read"));
    assert!(vault(&disk, 7).reply(AP).is_err());
    assert!(vault(&disk, 7).remove(AP).is_err());
    assert_eq!(disk.record.get(), Some(saved));
}

#[test]
fn failed_forget_blocks_reapproval_until_erase_succeeds() {
    let disk = Disk::default();
    vault(&disk, 7).store(AP, &[37; 16]).unwrap();
    let mut keys = KeyboardService::new(vault(&disk, 7));
    keys.approve(AP).unwrap();
    disk.fault.set(Some("erase"));
    assert!(keys.forget().1.is_err());
    assert!(keys.approve(AP).is_err());
    assert!(
        keys.connect(&[4, 3, 11, 0, 9, 0, 2, 1, 2, 3, 4, 5, 1, 0])
            .is_err()
    );
    disk.fault.set(None);
    keys.forget().1.unwrap();
    assert!(!vault(&disk, 7).contains(AP).unwrap());
    keys.approve(AP).unwrap();
}

#[test]
fn failed_store_consumes_the_pairing_and_cannot_be_retried_by_key_notification() {
    let disk = Disk::default();
    let mut keys = KeyboardService::new(vault(&disk, 7));
    keys.approve(AP).unwrap();
    let open = [4, 3, 11, 0, 9, 0, 2, 1, 2, 3, 4, 5, 1, 0];
    let paired = [4, 0x36, 7, 0, 2, 1, 2, 3, 4, 5];
    let mut notification = [37; 26];
    notification[..9].copy_from_slice(&[4, 0x18, 23, 2, 1, 2, 3, 4, 5]);
    notification[25] = 8;
    keys.connect(&open).unwrap();
    keys.packet(&paired).unwrap();
    keys.packet(&notification).unwrap();
    keys.packet(&[4, 6, 3, 0, 9, 0]).unwrap();
    disk.fault.set(Some("insert"));
    assert!(keys.packet(&[4, 8, 4, 0, 9, 0, 1]).is_err());
    disk.fault.set(None);
    assert!(keys.packet(&notification).is_err());
    assert!(keys.packet(&paired).is_err());
    assert!(keys.start_hid().is_err());
    assert!(disk.record.get().is_none());
    keys.packet(&[4, 5, 4, 0, 9, 0, 19]).unwrap();
    keys.connect(&open).unwrap();
    keys.packet(&paired).unwrap();
}

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Drive the production file client over the reviewed package with short
//! reads, bad metadata and a changing source. No controller is present.
extern crate std;

use crate::firmware::{bluetooth, wifi};
use raven_abi::{errno::Errno, types::Handle};
use raven_pi4::{
    bluetooth::PATCH,
    radio::{PI4_B, wifi_firmware},
};
use raven_proto_fs::{O_NOFOLLOW, O_RDONLY, OpenFlags, S_IFREG, Stat, flags::O_NONBLOCK};
use raven_scheme::{Client, Kernel};
use std::{cell::RefCell, format, fs, path::Path, rc::Rc, string::String, vec, vec::Vec};

const CHIP: (u32, u8) = (0x4345, 6);

#[derive(Default)]
struct Files {
    opened: Vec<String>,
    active: Option<Vec<u8>>,
    pos: usize,
    fault: Option<(&'static str, &'static str)>,
}

#[derive(Clone, Default)]
struct Source(Rc<RefCell<Files>>);

fn input(name: &str) -> Vec<u8> {
    fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../proprietary/firmware/cypress")
            .join(name),
    )
    .unwrap()
}

impl Kernel for Source {
    fn open(&self, path: &str, flags: u32) -> Result<Handle, Errno> {
        let name = path.strip_prefix("file:/usr/lib/firmware/cypress/").unwrap();
        assert_eq!(
            flags,
            u32::from(
                OpenFlags::from_linux(O_RDONLY | O_NOFOLLOW | O_NONBLOCK)
                    .unwrap()
                    .to_wire()
            )
        );
        let mut files = self.0.borrow_mut();
        assert!(files.active.is_none());
        files.opened.push(name.into());
        let mut data = input(name);
        if let Some((file, fault)) = files.fault
            && file == name
        {
            match fault {
                "replace" => data[0] ^= 1,
                "missing" => return Err(Errno::ENOENT),
                _ => (),
            }
        }
        files.pos = 0;
        files.active = Some(data);
        Ok(Handle::new(1, 0))
    }

    fn fstat(&self, _: Handle, out: &mut [u8; 64]) -> Result<(), Errno> {
        let files = self.0.borrow();
        let mut stat = Stat {
            mode: S_IFREG | 0o444,
            nlink: 1,
            size: files.active.as_ref().unwrap().len() as u64,
            ..Stat::default()
        };
        if let Some((file, fault)) = files.fault
            && files.opened.last().unwrap() == file
        {
            match fault {
                "writable" => stat.mode |= 0o200,
                "owner" => stat.uid = 1,
                "group" => stat.gid = 1,
                "linked" => stat.nlink = 2,
                "fifo" => stat.mode = raven_proto_fs::S_IFIFO | 0o444,
                "huge" => stat.size = u64::MAX,
                "short" => stat.size += 1,
                "growing" => stat.size -= 1,
                _ => (),
            }
        }
        stat.encode(out).unwrap();
        Ok(())
    }

    fn read(&self, _: Handle, _: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let mut files = self.0.borrow_mut();
        let data = &files.active.as_ref().unwrap()[files.pos..];
        let n = buf.len().min(data.len()).min(733);
        buf[..n].copy_from_slice(&data[..n]);
        files.pos += n;
        Ok(n)
    }

    fn close(&self, _: Handle) -> Result<(), Errno> {
        let mut files = self.0.borrow_mut();
        assert!(files.active.take().is_some());
        if files.fault == Some(("SHA256SUMS", "close")) {
            return Err(Errno::EIO);
        }
        Ok(())
    }
}

fn wifi_names() -> [String; 4] {
    let names = wifi_firmware(CHIP.0, CHIP.1, PI4_B).unwrap();
    [
        "SHA256SUMS".into(),
        format!("wifi/{}", names.code),
        format!("wifi/{}", names.nvram),
        format!("wifi/{}", names.clm),
    ]
}

#[test]
fn mounted_firmware_uses_one_open_per_file_and_an_exact_private_budget() {
    let source = Source::default();
    let client = Client::with_kernel(source.clone());
    let names = wifi_names();
    let size = names.iter().map(|name| input(name).len()).sum();
    let mut space = vec![0; size];
    assert!(wifi(&client, CHIP, PI4_B, &mut space, || Ok(())).is_ok());
    assert_eq!(source.0.borrow().opened, names);
    assert_eq!(
        wifi(&client, CHIP, PI4_B, &mut space[..size - 1], || Ok(())).err(),
        Some(Errno::ENOBUFS)
    );
    assert!(source.0.borrow().active.is_none());
    source.0.borrow_mut().opened.clear();
    assert!(bluetooth(&client, PI4_B, &mut space, || Ok(())).is_ok());
    assert_eq!(
        source.0.borrow().opened,
        ["SHA256SUMS".into(), format!("bluetooth/{PATCH}")]
    );
    assert!(source.0.borrow().active.is_none());
}

#[test]
fn mounted_firmware_rejects_bad_metadata_and_changed_bytes_before_use() {
    let source = Source::default();
    let client = Client::with_kernel(source.clone());
    let mut space = vec![0; wifi_names().iter().map(|s| input(s).len()).sum()];
    for fault in [
        "missing", "replace", "writable", "owner", "group", "linked", "fifo", "huge", "short",
        "growing", "close",
    ] {
        source.0.borrow_mut().fault = Some(("SHA256SUMS", fault));
        source.0.borrow_mut().opened.clear();
        assert!(
            wifi(&client, CHIP, PI4_B, &mut space, || Ok(())).is_err(),
            "{fault}"
        );
        assert_eq!(source.0.borrow().opened, ["SHA256SUMS"]);
        assert!(source.0.borrow().active.is_none());
    }
    for name in [
        "wifi/brcmfmac43455-sdio.bin",
        "wifi/brcmfmac43455-sdio.raspberrypi,4-model-b.txt",
        "wifi/cyfmac43455-sdio.clm_blob",
        "bluetooth/BCM4345C0.hcd",
    ] {
        source.0.borrow_mut().fault = Some((name, "replace"));
        let is_bt = name.starts_with("bluetooth/");
        assert_eq!(
            wifi(&client, CHIP, PI4_B, &mut space, || Ok(())).is_ok(),
            is_bt
        );
        assert_eq!(
            bluetooth(&client, PI4_B, &mut space, || Ok(())).is_ok(),
            !is_bt
        );
    }
}

#[test]
fn mounted_firmware_checks_identity_before_open_and_expiry_during_read() {
    let source = Source::default();
    let client = Client::with_kernel(source.clone());
    let mut space = vec![0; wifi_names().iter().map(|s| input(s).len()).sum()];
    assert!(wifi(&client, (CHIP.0, 9), PI4_B, &mut space, || Ok(())).is_err());
    assert!(bluetooth(&client, "brcm,bcm2711", &mut space, || Ok(())).is_err());
    assert!(source.0.borrow().opened.is_empty());
    let result = wifi(&client, CHIP, PI4_B, &mut space, || {
        if source.0.borrow().pos > 1000 {
            Err(Errno::ETIMEDOUT)
        } else {
            Ok(())
        }
    });
    assert_eq!(result.err(), Some(Errno::ETIMEDOUT));
    let files = source.0.borrow();
    assert!(files.active.is_none());
    assert_eq!(files.opened.len(), 2);
    assert!(files.pos < input(&files.opened[1]).len());
}

#[test]
fn mounted_patch_only_acquires_aux_after_verification_and_bounds_fifo_waits() {
    use crate::firmware::{BluetoothStartError, start_bluetooth};
    use raven_pi4::bluetooth::{Aux, Error};
    use std::cell::Cell;
    let source = Source::default();
    let client = Client::with_kernel(source.clone());
    let mut space = vec![0; input("SHA256SUMS").len() + input(&format!("bluetooth/{PATCH}")).len()];
    for (corrupt, deadline, limit) in [
        (true, 5000, 0),
        (false, 0, 0),
        (false, 13, 13),
        (false, 5000, 2000),
    ] {
        let now = Cell::new(0);
        source.0.borrow_mut().fault = corrupt.then_some(("bluetooth/BCM4345C0.hcd", "replace"));
        let result = start_bluetooth(
            &client,
            PI4_B,
            &mut space,
            deadline,
            || Ok(now.get()),
            |_| panic!(),
            || {
                assert!(!corrupt && deadline != 0 && source.0.borrow().active.is_none());
                Ok(Aux::new(|offset, value| {
                    assert_eq!((offset, value), (0x54, None));
                    assert!(now.get() < limit);
                    now.set(now.get() + 1);
                    Ok(0)
                }))
            },
        );
        assert_eq!(now.get(), limit);
        assert_eq!(
            result.err(),
            Some(if corrupt {
                BluetoothStartError::BeforeInstall(Errno::EBADMSG)
            } else if deadline == 0 {
                BluetoothStartError::BeforeInstall(Errno::ETIMEDOUT)
            } else {
                BluetoothStartError::RecoveryRequired(Error::Timeout)
            })
        );
    }
}

#[test]
fn mounted_patch_rejects_late_final_byte_even_with_global_time_left() {
    use crate::firmware::{BluetoothStartError, start_bluetooth};
    use raven_pi4::bluetooth::{Aux, Error};
    use std::cell::Cell;
    let mut space = vec![0; input("SHA256SUMS").len() + input(&format!("bluetooth/{PATCH}")).len()];
    let mut reply = [4, 14, 4, 1, 3, 12, 0].into_iter();
    let now = Cell::new(0);
    let mut tx = 0;
    let result = start_bluetooth(
        &Client::with_kernel(Source::default()),
        PI4_B,
        &mut space,
        12000,
        || Ok(now.get()),
        |_| panic!(),
        || {
            Ok(Aux::new(|offset, value| match (offset, value) {
                (0x54, None) => Ok(0x21),
                (0x40, Some(_)) => {
                    tx += 1;
                    if tx > 4 {
                        return Err(Error::Transport);
                    }
                    Ok(0)
                }
                (0x40, None) => {
                    let byte = reply.next().unwrap();
                    if reply.len() == 0 {
                        now.set(2000);
                    }
                    Ok(byte)
                }
                _ => panic!(),
            }))
        },
    );
    assert_eq!(
        result.err(),
        Some(BluetoothStartError::RecoveryRequired(Error::Timeout))
    );
    assert_eq!(tx, 4);
}

#[test]
fn mounted_patch_drives_the_exact_hcd_on_one_uart_and_retires_partial_uploads() {
    use crate::firmware::{BluetoothStartError, start_bluetooth};
    use raven_pi4::{
        bluetooth::{Aux, Error},
        radio::Hcd,
    };
    use std::{cell::Cell, collections::VecDeque};
    let patch = input(&format!("bluetooth/{PATCH}"));
    let mut space = vec![0; input("SHA256SUMS").len() + patch.len()];
    for fail in [true, false] {
        let now = Cell::new(0);
        let mut sent = Vec::new();
        let mut replies = VecDeque::new();
        let mut records = Hcd::new(&patch).unwrap();
        let mut count = 0;
        let mut complete = false;
        let result = start_bluetooth(
            &Client::with_kernel(Source::default()),
            PI4_B,
            &mut space,
            12000,
            || Ok(now.get()),
            |ms| {
                now.set(now.get() + u64::from(ms));
                Ok(())
            },
            || {
                Ok(Aux::new(|offset, value| match (offset, value) {
                    (0x54, None) => Ok(0x20 | u32::from(!replies.is_empty())),
                    (0x40, None) => Ok(u32::from(replies.pop_front().unwrap())),
                    (0x40, Some(byte)) => {
                        assert!(!complete && replies.is_empty());
                        sent.push(byte as u8);
                        if sent.len() < 4 || sent.len() < usize::from(sent[3]) + 4 {
                            return Ok(0);
                        }
                        let mut data = [0; 248];
                        let n = match count {
                            0 => {
                                assert_eq!(sent, [1, 3, 12, 0]);
                                0
                            }
                            1 => {
                                assert_eq!(sent, [1, 1, 16, 0]);
                                data[..8].copy_from_slice(&[9, 0, 0, 9, 15, 0, 0x19, 0x61]);
                                8
                            }
                            2 => {
                                assert_eq!(sent, [1, 20, 12, 0]);
                                data[..9].copy_from_slice(b"BCM4345C0");
                                248
                            }
                            3 => {
                                assert_eq!(sent, [1, 0x2e, 0xfc, 0]);
                                0
                            }
                            _ => {
                                if let Some(record) = records.next() {
                                    assert_eq!(now.get(), 1000);
                                    assert_eq!(&sent[1..], record);
                                    if fail && count == 5 {
                                        return Err(Error::Transport);
                                    }
                                } else {
                                    assert_eq!(now.get(), 5000);
                                    assert_eq!(sent, [1, 3, 12, 0]);
                                    complete = true;
                                }
                                0
                            }
                        };
                        replies.extend([4, 14, 4 + n, 1, sent[1], sent[2], 0]);
                        replies.extend(&data[..usize::from(n)]);
                        sent.clear();
                        count += 1;
                        Ok(0)
                    }
                    _ => panic!(),
                }))
            },
        );
        assert_eq!(
            result.err(),
            fail.then_some(BluetoothStartError::RecoveryRequired(Error::Transport))
        );
        assert_eq!(complete, !fail);
        assert_eq!(
            count,
            if fail {
                5
            } else {
                5 + Hcd::new(&patch).unwrap().count()
            }
        );
        assert!(replies.is_empty());
    }
}

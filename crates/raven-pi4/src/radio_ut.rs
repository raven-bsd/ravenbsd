// SPDX-License-Identifier: BSD-3-Clause
use crate::radio::*;

#[test]
fn sdio_function_probe_and_transfer_do_not_issue_disk_commands() {
    use crate::sdio::*;
    let mut commands = Vec::new();
    let mut host = |cmd: crate::command::EncodedCommand, data: &mut [u8]| {
        let index = cmd.command >> 8;
        commands.push(index);
        Ok(match index {
            5 => 0xa0ff8000,
            3 => 0x1234_0000,
            7 => {
                assert_eq!(cmd.argument, 0x1234_0000);
                0
            }
            52 => match (cmd.argument >> 9) & 0x1ffff {
                3 => 2,
                9 => 0x40,
                0x40 => 0x20,
                0x41 => 4,
                0x42 => 0xd0,
                0x43 => 2,
                0x44 => 0x45,
                0x45 => 0x43,
                _ => 0,
            },
            53 if cmd.argument == 0x1500_0004 => {
                data.copy_from_slice(&0x1006_4345u32.to_le_bytes());
                0
            }
            53 => {
                assert_eq!(cmd.argument, 0x1c00_0002);
                assert_eq!(cmd.block_size, 64);
                assert_eq!(cmd.block_count, 2);
                assert_eq!(data.len(), 128);
                data.fill(0x55);
                0
            }
            _ => panic!("unexpected command"),
        })
    };
    let mut card = Card::probe(&mut host, 4).unwrap();
    assert_eq!(card.product(), 0x4345);
    card.enable(1, 64, 4).unwrap();
    assert_eq!(card.bwfm_chip().unwrap(), (0x4345, 6));
    let mut data = [0; 128];
    card.transfer(1, 0, true, false, &mut data).unwrap();
    assert_eq!(data, [0x55; 128]);
    assert!(card.transfer(1, 0x1ffff, true, false, &mut data).is_err());
    assert!(card.transfer(2, 0, false, false, &mut data).is_err());
    assert_eq!(commands.last(), Some(&53));
    assert_eq!(&commands[commands.len() - 5..], &[52, 52, 52, 53, 53]);
}

#[test]
fn sdio_not_ready_has_a_bounded_timeout() {
    use crate::sdio::*;
    let mut attempts = 0;
    let mut host = |_: crate::command::EncodedCommand, _: &mut [u8]| {
        attempts += 1;
        Ok(0x20ff8000)
    };
    assert!(matches!(Card::probe(&mut host, 3), Err(Error::Timeout)));
    assert_eq!(attempts, 4);
}

#[test]
fn aux_exchange_reassembles_fragmented_event_with_a_single_deadline() {
    use crate::bluetooth::{Aux, Error};
    use std::collections::VecDeque;
    let mut sent = Vec::new();
    let mut incoming = VecDeque::from([4, 14, 4, 1, 3, 12, 0]);
    let mut ticks = 0;
    let mut port = Aux::new(|offset, value| {
        ticks += 1;
        match (offset, value) {
            (0x54, None) => Ok(if ticks % 2 == 0 {
                0x20 | u32::from(!incoming.is_empty())
            } else {
                0
            }),
            (0x40, None) => Ok(incoming.pop_front().unwrap()),
            (0x40, Some(byte)) => {
                sent.push(byte);
                Ok(0)
            }
            _ => panic!(),
        }
    });
    let mut event = [0; 258];
    let mut waits = 0;
    let mut wait = || {
        waits += 1;
        if waits > 24 {
            Err(Error::Transport)
        } else {
            Ok(())
        }
    };
    assert_eq!(port.exchange(&[1, 3, 12, 0], &mut event, &mut wait), Ok(7));
    assert_eq!(&event[..7], &[4, 14, 4, 1, 3, 12, 0]);
    assert_eq!(
        port.exchange(&[1, 3, 12, 0], &mut event, &mut wait),
        Err(Error::Transport)
    );
    assert_eq!(sent, [1, 3, 12, 0, 1, 3, 12, 0]);
}

#[test]
fn aux_uart_keeps_shared_enable_bits_and_aborts_on_overrun() {
    use crate::bluetooth::{Aux, Error};
    let mut regs = [0u32; 27];
    regs[1] = 6;
    regs[0x54 / 4] = 2;
    let mut port = Aux::new(|offset: usize, value: Option<u32>| {
        let slot = &mut regs[offset / 4];
        if let Some(value) = value {
            *slot = value;
        }
        if offset == 0x54 {
            return Ok(core::mem::take(slot));
        }
        Ok(*slot)
    });
    port.configure(250_000_000, 115_200).unwrap();
    assert_eq!(port.try_read(), Err(Error::Overrun));
    assert_eq!(port.try_write(1), Ok(false));
    assert_eq!(regs[1], 7);
    assert_eq!(regs[0x68 / 4], 270);
    assert_eq!(regs[0x60 / 4] & 3, 3);
}

#[test]
fn bluetooth_checks_identity_before_first_patch_record() {
    use crate::bluetooth::*;
    let mut events = vec![
        vec![4, 14, 4, 1, 3, 12, 0],
        vec![4, 14, 8, 1, 20, 12, 0, b'B', b'A', b'D', 0],
    ]
    .into_iter();
    let mut sent = Vec::new();
    let mut uart = |frame: &[u8], out: &mut [u8], _: u32| {
        sent.push(frame.to_vec());
        let event = events.next().unwrap();
        out[..event.len()].copy_from_slice(&event);
        Ok(event.len())
    };
    assert_eq!(
        initialize(&mut uart, b"BCM4345C0", &[0x4e, 0xfc, 0], |_| {}),
        Err(Error::Identity)
    );
    assert_eq!(sent, vec![vec![1, 3, 12, 0], vec![1, 20, 12, 0]]);
}

#[test]
fn stuck_sdio_cannot_delay_disk_completions_or_ack_a_restart() {
    use crate::sdio::{Controller, SharedHosts};
    use Controller::{Emmc2, Sdio};
    let mut line = SharedHosts::default();
    let mut masks = [0x3, 0x100];
    let dispatch = |line: &mut SharedHosts, status: [u32; 2], masks: &mut [u32; 2]| {
        line.dispatch(
            |source| status[source as usize],
            |source, write| {
                let reg = &mut masks[source as usize];
                if let Some(value) = write {
                    *reg = value;
                }
                *reg
            },
        )
    };
    let [disk, wifi] = dispatch(&mut line, [1, 0x100], &mut masks);
    assert_eq!(masks, [0, 0]);
    let disk = disk.unwrap();
    let wifi = wifi.unwrap();
    assert!(line.complete(Emmc2, wifi).is_none());
    masks[0] = line.complete(Emmc2, disk).unwrap();
    let [late, none] = dispatch(&mut line, [2, 0x100], &mut masks);
    assert!(none.is_none());
    assert!(line.complete(Emmc2, disk).is_none());
    masks[0] = line.complete(Emmc2, late.unwrap()).unwrap();
    line.retire(Sdio);
    masks[1] = 0x100;
    let [none, next] = dispatch(&mut line, [0, 0x100], &mut masks);
    assert!(none.is_none());
    assert!(line.complete(Sdio, wifi).is_none());
    assert_eq!(line.complete(Sdio, next.unwrap()), Some(0x100));
    assert_eq!(masks[0], 3);
}

#[test]
fn shared_irq_dispatches_only_asserted_enabled_sources() {
    let mut line = SharedLine::default();
    assert_eq!(line.dispatch(0b11, 0b01), 1);
    assert_eq!(line.dispatch(0b11, 0b11), 2);
    assert_eq!(line.dispatch(0b11, 0b11), 0);
    assert!(!line.ack(2));
    assert!(!line.ack(2));
    assert!(line.ack(1));
    assert_eq!(line.dispatch(3, 3), 3);
    assert!(!line.ack(1));
    assert!(line.retire(2));
}

#[test]
fn bwfm_nvram_is_terminated_padded_and_length_checked() {
    let mut scratch = [0xff; 64];
    let packed = crate::sdio::pack_nvram(b"# comment\r\n a = 1 \r\n\nb=2\n", &mut scratch).unwrap();
    assert_eq!(packed, b"a=1\0b=2\0\0\0\0\0\x03\x00\xfc\xff");
    for bad in [b"".as_slice(), b"a=b\0c=d", b"# comment\n", b"key"] {
        assert!(crate::sdio::pack_nvram(bad, &mut scratch).is_err());
    }
    assert!(crate::sdio::pack_nvram(b"a=b\n", &mut scratch[..11]).is_err());
}

#[test]
#[cfg(feature = "bwfm")]
fn bwfm_stops_before_writes_on_wrong_board_or_mismatched_firmware() {
    use crate::sdio::download;
    for board in ["raspberrypi,3-model-b-plus", "raspberrypi,4-model-b"] {
        assert!(
            download(
                (0x4345, 6),
                board,
                0xc0000,
                b"bad!",
                b"a=b\n",
                |_, _, _| panic!("unverified upload")
            )
            .is_err()
        );
    }
}

#[test]
fn bwfm_sdio_firmware_matches_board_and_revision() {
    assert_eq!(
        wifi_firmware(0x4345, 6, "raspberrypi,4-model-b")
            .unwrap()
            .nvram,
        "brcmfmac43455-sdio.raspberrypi,4-model-b.txt"
    );
    assert!(wifi_firmware(0x4345, 9, "raspberrypi,4-model-b").is_none());
    assert!(wifi_firmware(0x4345, 6, "raspberrypi,3-model-b-plus").is_none());
    assert!(wifi_firmware(0, 6, "raspberrypi,4-model-b").is_none());
}

#[test]
fn h4_reassembles_fragmented_events_and_acl_without_overrun() {
    let mut decoder = H4::<32>::default();
    for frame in [&[4, 14, 4, 1, 3, 12, 0][..], &[2, 1, 0, 3, 0, 4, 5, 6][..]] {
        let (&last, rest) = frame.split_last().unwrap();
        for &byte in rest {
            assert_eq!(decoder.push(byte), Ok(None));
        }
        assert_eq!(decoder.push(last), Ok(Some(frame)));
    }
    for &byte in &[2, 1, 0, 255] {
        assert_eq!(decoder.push(byte), Ok(None));
    }
    assert!(decoder.push(255).is_err());
    assert!(decoder.push(0xff).is_err());
}

#[test]
fn patch_requires_complete_hcd_records_before_download() {
    assert!(Hcd::new(&[]).is_none());
    assert!(Hcd::new(&[0x4c, 0xfc, 1, 0xaa, 0x4c, 0xfc, 2, 1]).is_none());
    let patch = [0x4c, 0xfc, 1, 0xaa, 0x4e, 0xfc, 0];
    let mut commands = Hcd::new(&patch).unwrap();
    assert_eq!(commands.next(), Some(&patch[..4]));
    assert_eq!(commands.next(), Some(&patch[4..]));
    assert_eq!(commands.next(), None);
}

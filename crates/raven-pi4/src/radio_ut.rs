// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use crate::radio::*;

#[test]
fn sdio_identification_clock_starts_only_after_reset_and_stability() {
    use crate::sdio::*;
    let mut regs = [0u32; 64];
    regs[63] = 2 << 16;
    let mut writes = Vec::new();
    let mut io = |reg: usize, value: Option<u32>| {
        let word = &mut regs[reg / 4];
        if let Some(value) = value {
            writes.push((reg, value));
            *word = if reg == 0x2c {
                (value & 0xffffff) | ((value & 1) << 1)
            } else {
                value
            };
        }
        Ok(*word)
    };
    assert!(initialize_host(&mut io, 0, || Ok(())).is_err());
    assert_eq!(
        initialize_host(&mut io, 100_000_000, || Ok(())),
        Ok(400_000)
    );
    assert_eq!(writes[0], (0x38, 0));
    assert_eq!(regs[11] & 7, 7);
    assert_eq!(regs[14], 0);
    assert_ne!(regs[13] & 0x23, 0);
    assert_eq!(
        initialize_host(&mut |_, _| Ok(1 << 24), 100_000_000, || Err(Error::Timeout)),
        Err(Error::Timeout)
    );
}

#[test]
fn sdio_common_cis_speed_rejects_reserved_values() {
    use crate::sdio::{Error, cis_transfer_hz};
    assert_eq!(cis_transfer_hz(0x32), Ok(25_000_000));
    assert_eq!(cis_transfer_hz(0x59), Ok(5_000_000));
    assert_eq!(cis_transfer_hz(0x00), Err(Error::Protocol));
    assert_eq!(cis_transfer_hz(0x36), Err(Error::Protocol));
    assert_eq!(cis_transfer_hz(0xb2), Err(Error::Protocol));
}

#[test]
fn bluetooth_reset_rejects_unexpected_return_data_before_version() {
    use crate::bluetooth::*;
    let mut count = 0;
    let result = probe_version(&mut |frame, reply, _| {
        count += 1;
        reply[..8].copy_from_slice(&[4, 14, 5, 1, frame[1], frame[2], 0, 1]);
        Ok(8)
    });
    assert_eq!(count, 1);
    assert_eq!(result, Err(Error::Completion));
}

#[test]
fn bluetooth_probe_returns_only_verified_local_version_fields() {
    use crate::bluetooth::*;
    let mut commands = Vec::new();
    let result = probe_version(&mut |request, reply, _| {
        commands.push(request.to_vec());
        let response: &[u8] = if request[1] == 3 {
            &[4, 14, 4, 1, 3, 12, 0]
        } else {
            &[4, 14, 12, 1, 1, 16, 0, 9, 3, 0, 9, 15, 0, 0x11, 0x66]
        };
        reply[..response.len()].copy_from_slice(response);
        Ok(response.len())
    })
    .unwrap();
    assert_eq!(commands, [vec![1, 3, 12, 0], vec![1, 1, 16, 0]]);
    assert_eq!(result, (15, 3, 0x6611));
    assert!(probe_version(&mut |_, _, _| Ok(0)).is_err());
}

#[test]
fn shared_mmc_gates_card_detection_until_the_sdio_owner_acks() {
    use crate::sdio::{CARD_INTERRUPT, Controller::*, MmcOwners};
    use core::cell::Cell;

    let mut owners = MmcOwners::new();
    assert!(owners.claim(Emmc2, 1));
    assert!(owners.claim(Sdio, 2));
    let card = CARD_INTERRUPT;
    let masks = [Cell::new(1), Cell::new(card)];
    let detecting = Cell::new(true);
    let signals = |source: crate::sdio::Controller, write| {
        let value = &masks[source as usize];
        if let Some(word) = write {
            if source == Sdio && word & card != 0 {
                assert!(detecting.get(), "restore status detection before signaling");
            }
            value.set(word);
        }
        value.get()
    };
    let status = |source| match source {
        Emmc2 => 1,
        Sdio if detecting.get() => card,
        Sdio => 0,
    };
    assert_eq!(
        owners.fire(status, signals, |enable| detecting.set(enable)),
        [Some(1), Some(2)]
    );
    assert!(!detecting.get());
    assert!(owners.ack(Emmc2, &1, signals, |enable| detecting.set(enable)));
    assert!(!detecting.get());
    assert_eq!(
        owners.fire(status, signals, |enable| detecting.set(enable)),
        [Some(1), None]
    );
    assert!(owners.ack(Sdio, &2, signals, |enable| detecting.set(enable)));
    assert!(detecting.get());
    assert_eq!(masks[Sdio as usize].get(), card);
}

#[test]
fn shared_mmc_owners_enforce_disk_first_and_isolated_ack() {
    use crate::sdio::{
        Controller::{Emmc2, Sdio},
        MmcOwners,
    };
    use core::cell::Cell;
    let mut owners = MmcOwners::new();
    let signals = [Cell::new(1), Cell::new(2)];
    let access = |source, write: Option<u32>| {
        let word = &signals[source as usize];
        if let Some(value) = write {
            word.set(value);
        }
        word.get()
    };
    let card_status = |_| panic!("command completions must not change card detection");
    assert!(!owners.claim(Sdio, 10));
    assert!(owners.claim(Emmc2, 20));
    assert!(!owners.claim(Emmc2, 21));
    assert_eq!(
        owners.fire(
            |s| {
                assert_eq!(s, Emmc2);
                1
            },
            access,
            card_status
        ),
        [Some(20), None]
    );
    assert!(owners.claim(Sdio, 10));
    assert_eq!(owners.fire(|_| 3, access, card_status), [None, Some(10)]);
    assert!(!owners.ack(Sdio, &20, access, card_status));
    assert!(owners.ack(Emmc2, &20, access, card_status));
    assert_eq!(owners.fire(|_| 3, access, card_status), [Some(20), None]);
    assert!(owners.remove(Sdio, &10, access));
    assert!(owners.claim(Sdio, 11));
    assert!(!owners.ack(Sdio, &10, access, card_status));
    assert_eq!(signals[1].get(), 0);
    assert!(owners.ack(Emmc2, &20, access, card_status));
    assert_eq!(signals[0].get(), 1);
    assert!(!owners.ack(Emmc2, &20, access, card_status));
    assert!(owners.remove(Emmc2, &20, access));
    assert!(!owners.empty());
    assert!(owners.remove(Sdio, &11, access));
    assert!(owners.empty());
}

#[test]
fn sdio_pio_uses_word_accesses_and_never_arms_dma_or_storage_signals() {
    use crate::{
        DataTransfer, ResponseKind,
        command::{DataDirection, encode_registers},
        sdio::*,
    };
    let mut writes = Vec::new();
    let mut status = 0;
    let mut io = |reg: usize, value: Option<u32>| {
        if let Some(value) = value {
            writes.push((reg, value));
            match reg {
                0x0c => status = 0x23,
                0x30 => status &= !value,
                _ => {}
            }
        }
        Ok(match reg {
            0x30 => status,
            0x20 => 0x44332211,
            0x10 => 0x1034, // R5 state and data, with no error flags.
            _ => 0,
        })
    };
    let mut data = [0; 5];
    let cmd = encode_registers(
        53,
        0x11000005,
        ResponseKind::R1,
        Some(DataTransfer::new(5, 1, DataDirection::Read).unwrap()),
    );
    assert_eq!(pio(&mut io, cmd, &mut data, || Ok(())), Ok(0x1034));
    assert_eq!(data, [0x11, 0x22, 0x33, 0x44, 0x11]);
    assert!(
        writes
            .iter()
            .all(|&(reg, v)| reg != 0 && reg != 0x38 && (reg != 0x0c || v & 1 == 0))
    );
    assert_eq!(status, 0);
    for mut bad in [cmd, cmd, cmd].into_iter().enumerate() {
        match bad.0 {
            0 => bad.1.command = 17 << 8,
            1 => bad.1.transfer_mode |= 1,
            _ => bad.1.block_count = 2,
        }
        assert!(pio(&mut |_, _| panic!(), bad.1, &mut data, || Ok(())).is_err());
    }
    assert_eq!(
        pio(&mut |_, _| Ok(3), cmd, &mut data, || Err(Error::Timeout)),
        Err(Error::Timeout)
    );
    assert_eq!(
        pio(
            &mut |r, _| Ok(if r == 0x30 { 1 << 17 } else { 0 }),
            cmd,
            &mut data,
            || Ok(())
        ),
        Err(Error::Protocol)
    );
}

#[test]
fn sdio_card_interrupt_enable_preserves_other_status_and_signal_sources() {
    use crate::sdio::Sdhci;
    use core::cell::RefCell;
    let regs = RefCell::new([0u32; 64]);
    regs.borrow_mut()[0x34 / 4] = 0x03ff_0033;
    regs.borrow_mut()[0x38 / 4] = 0x0001_0000;
    let mut io = |reg: usize, value: Option<u32>| {
        if let Some(value) = value {
            regs.borrow_mut()[reg / 4] = value;
        }
        Ok(regs.borrow()[reg / 4])
    };
    let mut check = || Ok(());
    let mut delay = |_: u32| Ok(());
    let mut host = Sdhci::new(100_000_000, &mut io, &mut check, &mut delay);
    assert_eq!(host.set_card_interrupt(true), Ok(()));
    assert_eq!(regs.borrow()[0x34 / 4], 0x03ff_0133);
    assert_eq!(regs.borrow()[0x38 / 4], 0x0001_0100);
    assert_eq!(host.set_card_interrupt(false), Ok(()));
    assert_eq!(regs.borrow()[0x34 / 4], 0x03ff_0033);
    assert_eq!(regs.borrow()[0x38 / 4], 0x0001_0000);
}

#[test]
fn sdio_pio_reports_cmd53_r5_error_before_waiting_for_data() {
    use crate::{
        DataTransfer, Register, ResponseKind,
        command::{DataDirection, encode_registers},
        sdio::{Error, pio},
    };
    let cmd = encode_registers(
        53,
        0x11000004,
        ResponseKind::R1,
        Some(DataTransfer::new(4, 1, DataDirection::Read).unwrap()),
    );
    let mut status = 0;
    let mut data = [0x5a; 4];
    let mut io = |reg, value: Option<u32>| {
        if reg == Register::TransferMode.offset() {
            status = 1 | (1 << 8); // CMD done and unrelated card IRQ; there is no data.
        }
        if reg == Register::NormalInterruptStatus.offset() {
            if let Some(value) = value {
                status &= !value;
            }
            return Ok(status);
        }
        assert_ne!(reg, Register::DataPort.offset());
        Ok(if reg == Register::Response0.offset() {
            1 << 9 // R5 FUNCTION_NUMBER, as defined in the pinned Linux sdio.h.
        } else {
            0
        })
    };
    assert_eq!(
        pio(&mut io, cmd, &mut data, || Err(Error::Timeout)),
        Err(Error::Protocol)
    );
    assert_eq!(data, [0x5a; 4]);
    assert_eq!(status, 1 << 8);
}

#[test]
fn sdio_inventory_uses_each_functions_own_fbr_and_cis() {
    use crate::sdio::{Card, Error};

    // Function 0 is an approved card, but it does not supply the MANFID for
    // function 1. Its attach arguments come from its own CIS and FBR.
    let mut host = |cmd: crate::EncodedCommand, _: &mut [u8]| {
        Ok(match cmd.command >> 8 {
            5 => 0xb0ff8000,
            3 => 1 << 16,
            7 => 0,
            52 => {
                assert_eq!(cmd.argument >> 26, 0, "inventory must use function 0 reads");
                let reg = cmd.argument >> 9;
                let value: u8 = match reg {
                    10 => 0x10,
                    0x100 => 0xcf,
                    0x101 => 0x21,
                    0x10a => 0x11,
                    0x200 => 0x87,
                    0x20a => 0x12,
                    0x300 => 0x40,
                    0x30a => 0x13,
                    0x1000..=0x1006 => {
                        [0x20, 4, 0xd0, 2, 0x45, 0x43, 0xff][(reg - 0x1000) as usize]
                    }
                    0x1100..=0x110a => [0, 0x80, 1, 0x77, 0x20, 4, 0xd0, 2, 0xa6, 0xa9, 0xff]
                        [(reg - 0x1100) as usize],
                    0x1200 => 0xff, // Function 2 need not have its own MANFID to attach.
                    0x1300..=0x1306 => {
                        [0x20, 4, 0x34, 0x12, 0xcd, 0xab, 0xff][(reg - 0x1300) as usize]
                    }
                    _ => 0,
                };
                u32::from(value)
            }
            _ => return Err(Error::Protocol),
        })
    };
    let mut card = Card::probe(&mut host, 1).unwrap();
    assert_eq!(card.function_count(), 3); // OCR excludes function 0.
    let inventory = card.inventory().unwrap();
    let functions = inventory.functions();
    assert_eq!(functions.len(), 4);
    for (number, function) in functions.iter().enumerate() {
        assert_eq!(usize::from(function.number), number);
    }
    assert_eq!(functions[0].cis.manfid, Some((0x02d0, 0x4345)));
    assert_eq!(functions[1].interface, 0x21);
    assert_eq!(functions[1].cis.manfid, Some((0x02d0, 0xa9a6)));
    assert_eq!(functions[1].cis.range(), 0x1100..0x110b);
    assert_eq!(functions[2].interface, 7);
    assert_eq!(functions[2].cis.manfid, None);
    assert_eq!(functions[3].interface, 0);
    assert_eq!(functions[3].cis.manfid, Some((0x1234, 0xabcd)));
}

#[test]
fn sdio_hosted_card_preserves_response_and_validates_one_command_at_a_time() {
    use crate::sdio::{Card, Error};
    use core::cell::Cell;

    let seen_data = Cell::new(0);
    let mut host = |cmd: crate::EncodedCommand, data: &mut [u8]| {
        Ok(match cmd.command >> 8 {
            5 => 0xa0ff8000,
            3 => 0x1234 << 16,
            7 => 0,
            52 => match cmd.argument >> 9 {
                10 => 0x10,
                0x10a => 0x11,
                0x20a => 0x12,
                0x1000..=0x1006 => {
                    [0x20, 4, 0xd0, 2, 0xa6, 0xa9, 0xff][((cmd.argument >> 9) - 0x1000) as usize]
                }
                0x1100 | 0x1200 => 0xff,
                0x80000 => 0x10a5, // Function 1, register 0: valid R5 state and data.
                0x80001 => 0x08a5, // Function 1, register 1: error and nonzero data.
                _ => 0,
            },
            53 => {
                seen_data.set(seen_data.get() + 1);
                assert_eq!((cmd.block_size, cmd.block_count), (512, 1));
                assert_eq!(data.len(), 512);
                data.fill(0x5a);
                0x1000
            }
            _ => panic!("a hosted command escaped validation"),
        })
    };
    let card = Card::probe(&mut host, 1).unwrap();
    let mut card = card.into_netbsd().unwrap();
    assert_eq!(card.relative_address(), 0x1234);
    assert_eq!(card.execute(52, 0x1000_0000, 0, &mut []), Ok(0x10a5));
    assert_eq!(
        card.execute(52, 0x1000_0200, 0, &mut []),
        Err(Error::Protocol)
    );
    assert_eq!(card.execute(52, 0x3000_0000, 0, &mut []), Err(Error::Range));
    let mut bytes = [0; 512];
    assert_eq!(
        card.execute(53, 0x1400_0000, 511, &mut bytes),
        Err(Error::Range)
    );
    assert_eq!(
        card.execute(53, 0x1800_0000, 512, &mut bytes),
        Err(Error::Range)
    );
    assert_eq!(
        card.execute(17, 0, 512, &mut bytes),
        Err(Error::Unsupported)
    );
    assert_eq!(seen_data.get(), 0);
    assert_eq!(card.execute(53, 0x1400_0000, 512, &mut bytes), Ok(0x1000));
    assert_eq!(seen_data.get(), 1);
    assert_eq!(bytes, [0x5a; 512]);
}

#[test]
fn sdio_inventory_does_not_publish_partial_results_after_cmd52_or_cis_failure() {
    use crate::sdio::{Card, Error};
    #[derive(PartialEq, Eq)]
    enum Fault {
        RejectedInterface,
        TimedOutCis,
        NullCisPointer,
        TupleOutOfBounds,
        ShortManfid,
    }
    use Fault::*;
    for (fault, expected) in [
        (RejectedInterface, Error::Protocol),
        (TimedOutCis, Error::Timeout),
        (NullCisPointer, Error::Protocol),
        (TupleOutOfBounds, Error::Protocol),
        (ShortManfid, Error::Protocol),
    ] {
        let mut host = |cmd: crate::EncodedCommand, _: &mut [u8]| {
            Ok(match cmd.command >> 8 {
                5 => 0xa0ff8000,
                3 => 1 << 16,
                7 => 0,
                52 => {
                    assert_eq!(cmd.argument >> 26, 0);
                    match cmd.argument >> 9 {
                        10 => 0x10,
                        reg @ 0x1000..=0x1006 => {
                            [0x20, 4, 0xd0, 2, 0xa6, 0xa9, 0xff][(reg - 0x1000) as usize]
                        }
                        0x100 if fault == RejectedInterface => 0x0800, // R5 ERROR.
                        0x10a if fault == NullCisPointer => 0,
                        0x109 if fault == TupleOutOfBounds => 0xef,
                        0x10a if fault == TupleOutOfBounds => 0x7f,
                        0x10b if fault == TupleOutOfBounds => 1,
                        0x10a => 0x11,
                        0x1100 if fault == TimedOutCis => return Err(Error::Timeout),
                        0x1100 => 0x20,
                        0x1101 => 3, // Truncated MANFID.
                        0x17fef => 0x80,
                        0x17ff0 => 0x20, // Unknown tuple crosses the end of CIS space.
                        reg if reg >= 0x200 => panic!("read past failed function: {reg:#x}"),
                        _ => 0,
                    }
                }
                _ => panic!("unexpected command"),
            })
        };
        let mut card = Card::probe(&mut host, 1).unwrap();
        assert_eq!(card.inventory().err(), Some(expected));
    }
}

#[test]
fn clm_transfer_waits_for_matching_completions_and_preserves_every_byte() {
    use crate::bcdc::Control;
    for len in [1, 1399, 1400, 1401, 2676, 2800, 2801] {
        let data: Vec<u8> = (0..len).map(|i| i as u8).collect();
        let mut received = Vec::new();
        let mut index = 0u16;
        let mut ctl = Control::default();
        ctl.load_clm(&data, &mut [0xff; 1436], |buf, n| {
            let size = (len - received.len()).min(1400);
            assert_eq!(n, 36 + size);
            assert_eq!(&buf[..4], &263u32.to_le_bytes());
            assert_eq!(&buf[4..8], &((n - 16) as u32).to_le_bytes());
            assert_eq!(&buf[8..14], &[2, 0, index as u8, 0, 0, 0]);
            assert_eq!(&buf[16..24], b"clmload\0");
            let flags = (u8::from(index == 0) << 1) | (u8::from(received.len() + size == len) << 2);
            assert_eq!(&buf[24..28], &[flags, 0x10, 2, 0]);
            assert_eq!(&buf[28..32], &(size as u32).to_le_bytes());
            assert_eq!(&buf[32..36], &[0; 4]);
            received.extend_from_slice(&buf[36..n]);
            index += 1;
            buf[4..8].fill(0);
            Ok(16)
        })
        .unwrap();
        assert_eq!(received, data);
        assert_eq!(index as usize, len.div_ceil(1400));
    }
}

#[test]
fn clm_stops_on_missing_input_short_buffer_or_failed_command() {
    use crate::{bcdc::Control, sdio::Error};
    let mut ctl = Control::default();
    assert_eq!(
        ctl.load_clm(&[], &mut [0; 1436], |_, _| panic!()),
        Err(Error::Firmware)
    );
    assert_eq!(
        ctl.load_clm(&[1; 1401], &mut [0; 1435], |_, _| panic!()),
        Err(Error::Range)
    );
    for failure in [
        Error::Timeout,
        Error::Firmware,
        Error::Protocol,
        Error::Range,
    ] {
        let mut ctl = Control::default();
        let mut calls = 0;
        let result = ctl.load_clm(&[1; 2801], &mut [0; 1436], |buf, _| {
            calls += 1;
            buf[4..8].fill(0);
            if calls == 2 {
                match failure {
                    Error::Timeout => return Err(Error::Timeout),
                    Error::Firmware => buf[12] = 1,
                    Error::Protocol => buf[10] = 0,
                    _ => return Ok(buf.len() + 1),
                }
            }
            Ok(16)
        });
        assert_eq!(result, Err(failure));
        assert_eq!(calls, 2);
    }
}

#[test]
fn bcdc_matches_one_command_and_never_treats_an_event_as_data() {
    use crate::{bcdc::Control, sdio::Error};
    let mut ctl = Control::default();
    let mut packet = [0xff; 64];
    let get = ctl.get("cur_etheraddr", 6, &mut packet).unwrap();
    assert_eq!(&get[..8], &[6, 1, 0, 0, 20, 0, 0, 0]);
    assert_eq!(&get[16..], b"cur_etheraddr\0\0\0\0\0\0\0");
    let mut reply = get.to_vec();
    assert!(ctl.set("country", b"XX", &mut packet).is_err());
    reply[4] = 6;
    reply[16..22].copy_from_slice(&[2, 0, 0, 0, 0, 3]);
    for (pos, value) in [(0, 7), (4, 21), (9, 16), (10, 15), (8, 2)] {
        let mut bad = reply.clone();
        bad[pos] = value;
        assert_eq!(ctl.complete(&bad), Err(Error::Protocol));
    }
    assert_eq!(ctl.complete(&reply), Ok(&[2, 0, 0, 0, 0, 3][..]));
    assert!(ctl.complete(&reply).is_err());
    let set = ctl.set("mpc", &1u32.to_le_bytes(), &mut packet).unwrap();
    assert_eq!(&set[16..], b"mpc\0\x01\0\0\0");
    set[8] |= 1;
    assert_eq!(ctl.complete(set), Err(Error::Firmware));
    assert!(ctl.get("bad\0var", 4, &mut packet).is_err());
    assert!(ctl.get("ver", usize::MAX, &mut packet).is_err());
}

#[test]
fn bcdc_data_requires_current_association_and_supplicant_keys() {
    use crate::{
        bcdc::{Frame, Station},
        sdio::Sdpcm,
    };
    let mut link = Station::default();
    let mut bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 })).unwrap();
    let mut wire = [0; 64];
    let mut packet = [0; 22];
    packet[0] = 0x20;
    packet[3] = 1;
    packet[20..].copy_from_slice(&[8, 0]);
    assert!(link.receive(2, &packet).is_err());
    assert!(
        link.transmit(&mut bus, &packet[8..], &mut wire, |_| panic!())
            .is_err()
    );
    let mut event = [0; 76];
    event[0] = 0x20;
    event[16..18].copy_from_slice(&[0x88, 0x6c]);
    event[23..28].copy_from_slice(&[0, 16, 24, 0, 1]);
    event[31] = 1;
    event[35] = 16;
    event[52..58].copy_from_slice(&[2, 1, 2, 3, 4, 5]);
    assert!(link.receive(2, &event).is_err());
    let Frame::Associated(first) = link.receive(1, &event).unwrap() else {
        panic!()
    };
    assert!(link.receive(2, &packet).is_err());
    packet[20..].copy_from_slice(&[0x88, 0x8e]);
    assert_eq!(link.receive(2, &packet), Ok(Frame::Eapol(&packet[8..])));
    let mut keys = [0; 18];
    keys[..6].copy_from_slice(&first.bssid);
    keys[12..].copy_from_slice(&[0x88, 0x8e, 2, 1, 0, 0]);
    link.send_eapol(first, &mut bus, &keys, &mut wire, |frame| {
        assert_eq!(&frame[16..34], &keys);
        Ok(())
    })
    .unwrap();
    bus.receive(&[13, 0, 242, 255, 0, 0, 0, 12, 0, 3, 0, 0, 0])
        .unwrap();
    for (pos, value) in [(0, 4), (12, 8), (17, 1)] {
        let mut bad = keys;
        bad[pos] = value;
        assert!(
            link.send_eapol(first, &mut bus, &bad, &mut wire, |_| panic!())
                .is_err()
        );
    }
    assert!(
        link.transmit(&mut bus, &packet[8..], &mut wire, |_| panic!())
            .is_err()
    );
    packet[20..].copy_from_slice(&[8, 0]);
    link.keys_installed(first).unwrap();
    assert_eq!(link.receive(2, &packet), Ok(Frame::Ethernet(&packet[8..])));
    link.transmit(&mut bus, &packet[8..], &mut wire, |out| {
        assert_eq!(&out[4..8], &[1, 2, 0, 12]);
        assert_eq!(&out[12..16], &[0x20, 0, 0, 0]);
        assert_eq!(&out[16..30], &packet[8..]);
        Ok(())
    })
    .unwrap();
    for (i, bad) in [(0, 0x10), (2, 1), (3, 2)] {
        let mut corrupt = packet;
        corrupt[i] = bad;
        assert!(link.receive(2, &corrupt).is_err());
    }
    event[31] = 0;
    assert_eq!(link.receive(1, &event), Ok(Frame::Disconnected));
    assert!(link.receive(2, &packet).is_err());
    event[31] = 1;
    let Frame::Associated(next) = link.receive(1, &event).unwrap() else {
        panic!()
    };
    assert_ne!(first, next);
    assert!(
        link.send_eapol(first, &mut bus, &keys, &mut wire, |_| panic!())
            .is_err()
    );
    assert!(link.keys_installed(first).is_err());
    assert!(link.receive(2, &packet).is_err());
    link.keys_installed(next).unwrap();
    link.disconnect();
    assert!(link.receive(2, &packet).is_err());
}

#[test]
fn keyboard_bond_matches_connection_address_and_forget_releases_keys() {
    use crate::bluetooth::KeyboardBond;
    let addr = [1, 2, 3, 4, 5, 6];
    let connection = [4, 3, 11, 0, 0x33, 0, 1, 2, 3, 4, 5, 6, 1, 0];
    let report = [
        2, 0x33, 0x20, 14, 0, 10, 0, 0x41, 0, 0xa1, 1, 0, 0, 4, 0, 0, 0, 0, 0,
    ];
    let mut bond = KeyboardBond::default();
    assert!(bond.connect(&connection, 0x41).is_err());
    bond.approve(addr).unwrap();
    for (pos, value) in [(6, 2), (12, 0), (3, 1)] {
        let mut bad = connection;
        bad[pos] = value;
        assert!(bond.connect(&bad, 0x41).is_err());
    }
    for reconnect in [false, true] {
        bond.connect(&connection, 0x41).unwrap();
        assert!(bond.input(&report).is_err());
        bond.event(&[4, 6, 3, 0, 0x33, 0]).unwrap();
        assert!(bond.input(&report).is_err());
        bond.event(&[4, 8, 4, 0, 0x33, 0, 1]).unwrap();
        assert!(bond.input(&report).is_err());
        assert!(bond.verified([2; 6], 0x33).is_err());
        assert!(bond.verified(addr, 0x34).is_err());
        bond.verified(addr, 0x33).unwrap();
        assert!(bond.input(&report).unwrap().iter().any(|k| {
            raven_usb_hid::encode_event(k, raven_usb_hid::TerminalModes::default())
                .is_some_and(|bytes| bytes.as_slice() == b"a")
        }));
        assert_eq!(bond.input(&report).unwrap().count, 0);
        let released = if reconnect {
            bond.forget()
        } else {
            bond.event(&[4, 5, 4, 0, 0x33, 0, 19]).unwrap()
        };
        assert!(released.iter().any(|k| !k.pressed && k.usage == 4));
        assert!(bond.input(&report).is_err());
    }
    assert!(bond.connect(&connection, 0x41).is_err());
}

#[test]
fn classic_keyboard_requires_bond_authentication_encryption_and_matching_cid() {
    use crate::bluetooth::ClassicKeyboard;
    let mut keyboard = ClassicKeyboard::new(0x33, 0x41).unwrap();
    let mut report = [
        2, 0x33, 0x20, 14, 0, 10, 0, 0x41, 0, 0xa1, 1, 2, 0, 4, 0, 0, 0, 0, 0,
    ];
    let auth = [4, 6, 3, 0, 0x33, 0];
    let mut encryption = [4, 8, 4, 0, 0x33, 0, 1];
    assert!(keyboard.input(&report).is_err());
    keyboard.event(&auth).unwrap();
    assert!(keyboard.input(&report).is_err());
    keyboard.event(&encryption).unwrap();
    assert!(keyboard.input(&report).is_err());
    keyboard.verify_bond().unwrap();
    for (i, v) in [
        (1, 0x34),
        (2, 0x10),
        (3, 13),
        (5, 9),
        (7, 0x42),
        (9, 0xa2),
        (10, 2),
        (12, 1),
    ] {
        let mut bad = report;
        bad[i] = v;
        assert!(keyboard.input(&bad).is_err());
    }
    let keys = keyboard.input(&report).unwrap();
    assert!(keys.iter().any(|key| {
        raven_usb_hid::encode_event(key, raven_usb_hid::TerminalModes::default())
            .is_some_and(|bytes| bytes.as_slice() == b"A")
    }));
    assert_eq!(keyboard.input(&report).unwrap().count, 0);
    encryption[6] = 0;
    let released = keyboard.event(&encryption).unwrap();
    assert!(released.iter().any(|key| key.usage == 4 && !key.pressed));
    report[13] = 5;
    assert!(keyboard.input(&report).is_err());
    encryption[6] = 1;
    keyboard.event(&encryption).unwrap();
    assert!(keyboard.input(&report).is_err());
    keyboard.event(&[4, 5, 4, 0, 0x33, 0, 19]).unwrap();
    assert!(keyboard.event(&auth).is_err());
}

#[test]
fn bwfm_ready_mailbox_and_sdpcm_credits_require_valid_frames() {
    use crate::sdio::{Error, Sdpcm};
    let mut trace = Vec::new();
    let mut bus = Sdpcm::start(4, |offset, value| {
        trace.push((offset, value));
        Ok(match (offset, value) {
            (0x20, None) => 0xc0,
            (0x4c, None) => 0x40008,
            _ => 0,
        })
    })
    .unwrap();
    assert_eq!(
        trace,
        [
            (0x48, Some(0x40000)),
            (0x20, None),
            (0x20, Some(0x80)),
            (0x4c, None),
            (0x40, Some(2))
        ]
    );
    let mut buf = [0xff; 64];
    assert_eq!(
        bus.send_control(&[1, 2], &mut buf, |_| Err(Error::Timeout)),
        Err(Error::Timeout)
    );
    bus.send_control(&[1, 2], &mut buf, |packet| {
        assert_eq!(
            packet,
            &[14, 0, 241, 255, 0, 0, 0, 12, 0, 0, 0, 0, 1, 2, 0, 0]
        );
        Ok(())
    })
    .unwrap();
    let mut frame = [13, 0, 242, 255, 0, 0, 0, 12, 0, 3, 0, 0, 9, 0, 0, 0];
    for (index, bad) in [(0, 12), (2, 0), (7, 11), (7, 13), (7, 16), (4, 1), (9, 200)] {
        let mut broken = frame;
        broken[index] = bad;
        assert!(bus.receive(&broken).is_err());
        assert_eq!(bus.credits(), 0);
    }
    assert_eq!(bus.receive(&frame), Ok((0, &[9][..])));
    assert_eq!(bus.credits(), 2);
    assert!(bus.receive(&frame).is_err());
    frame[4] = 1;
    frame[9] = 1;
    assert!(bus.receive(&frame).is_ok());
    assert_eq!(bus.credits(), 0);
    assert!(matches!(Sdpcm::start(2, |_, _| Ok(0)), Err(Error::Timeout)));
    for msg in [0x40018, 0x30008] {
        assert!(matches!(
            Sdpcm::start(2, |offset, _| Ok(if offset == 0x20 { 128 } else { msg })),
            Err(Error::Firmware)
        ));
    }
}

#[test]
fn le_reports_are_validated_before_discovery_and_do_not_create_trust() {
    use crate::bluetooth::*;
    let event = [
        4, 0x3e, 24, 2, 2, 0, 1, 1, 2, 3, 4, 5, 6, 2, 1, 6, 0xc0, 4, 0, 6, 5, 4, 3, 2, 1, 0, 0xd0,
    ];
    let mut reports = Vec::new();
    let mut bad = event;
    bad[25] = 1;
    assert!(le_reports(&bad, |r| reports.push(r.rssi)).is_err());
    assert!(reports.is_empty());
    le_reports(&event, |r| reports.push(r.rssi)).unwrap();
    assert_eq!(reports, [-64, -48]);
    for end in 0..event.len() {
        assert!(le_reports(&event[..end], |_| panic!()).is_err());
    }
}

#[test]
fn sdio_function_and_clock_failures_unwind_only_the_owned_state() {
    // Transport errors can follow a successful write on the wire.
    for (fault, write) in [(3, false), (0x110, true), (0x111, true), (2, true)] {
        sdio_fault(fault, write, false);
    }
}

#[test]
fn sdio_lost_alp_completion_restores_clock() {
    sdio_fault(0x1000e, true, false);
    sdio_fault(0x1000e, false, false);
}

#[test]
fn sdio_cleanup_failure_blocks_new_commands() {
    sdio_fault(3, false, true);
}

fn sdio_fault(fault: u32, write: bool, stuck: bool) {
    use crate::sdio::*;
    let mut ioex = 4;
    let mut block = [0, 1];
    let mut clock = 0x20;
    let mut injected = false;
    let mut host = |cmd: crate::EncodedCommand, _: &mut [u8]| {
        let reg = (cmd.argument >> 9) & 0x1ffff;
        let writing = cmd.argument >> 31 != 0;
        let value = cmd.argument as u8;
        let reply = match cmd.command >> 8 {
            5 => 0xa0ff8000,
            3 => 1 << 16,
            7 => 0,
            52 => match reg {
                2 => {
                    if writing {
                        assert_eq!(value & !2, ioex & !2);
                        if stuck && injected {
                            return Err(Error::Timeout);
                        }
                        ioex = value;
                    }
                    u32::from(ioex)
                }
                3 => {
                    if fault == 3 {
                        ioex |= 0x08;
                    }
                    2
                }
                9 => 0x40,
                0x40..=0x45 => [0x20, 4, 0xd0, 2, 0xa6, 0xa9][(reg - 0x40) as usize],
                0x110 | 0x111 => {
                    let slot = &mut block[(reg - 0x110) as usize];
                    if writing {
                        *slot = value;
                    }
                    u32::from(*slot)
                }
                0x1000e => {
                    if writing {
                        clock = value;
                    }
                    u32::from(clock)
                }
                _ => 0,
            },
            _ => panic!("unexpected command"),
        };
        if cmd.command >> 8 == 52
            && !injected
            && reg == fault
            && writing == write
            && (reg != 0x1000e || clock == 0x28)
        {
            injected = true;
            return Err(Error::Protocol);
        }
        Ok(reply)
    };
    let mut card = Card::probe(&mut host, 1).unwrap();
    let result = card
        .enable(1, 64, 2)
        .and_then(|_| card.bwfm_chip(|_| Ok(())));
    if stuck {
        assert_eq!(
            card.direct(0, 2, None),
            Err(Error::RecoveryRequired),
            "reused card after rollback failed"
        );
        assert_eq!(result, Err(Error::RecoveryRequired));
        return;
    }
    assert_eq!(result, Err(Error::Protocol));
    assert!(injected);
    assert_eq!(clock, 0x20, "ALP left requested");
    if fault != 0x1000e {
        assert_eq!(
            ioex,
            if fault == 3 { 12 } else { 4 },
            "IOEx after {fault:#x}"
        );
        assert_eq!(block, [0, 1], "FBR after {fault:#x}");
    }
}

#[test]
fn sdmmc_prepares_both_block_sizes_before_claiming_functions() {
    use crate::sdio::{Card, Error};
    use core::cell::{Cell, RefCell};

    let ioex = Cell::new(0b1100); // Function 2 and a sibling were already enabled.
    let fbr = RefCell::new([[0, 1], [0, 1]]);
    let writes = RefCell::new(Vec::new());
    let fail_block = Cell::new(true);
    let fail_restore = Cell::new(false);
    let fail_ready = Cell::new(true);
    let mut host = |cmd: crate::EncodedCommand, data: &mut [u8]| match cmd.command >> 8 {
        5 => Ok(0xb0ff8000),
        3 => Ok(0x12340000),
        7 => Ok(0),
        52 => {
            let reg = (cmd.argument >> 9) & 0x1ffff;
            let value = cmd.argument as u8;
            let write = cmd.argument >> 31 != 0;
            if write {
                writes.borrow_mut().push((reg, value));
            }
            Ok(match reg {
                2 => {
                    if write {
                        assert_ne!(value & 8, 0, "sibling IOEx bit lost");
                        ioex.set(value);
                    }
                    u32::from(ioex.get())
                }
                3 if fail_ready.replace(false) => return Err(Error::Timeout),
                3 => u32::from(ioex.get()),
                9 => 0x40,
                10 | 11 => 0,
                0x40..=0x45 => [0x20, 4, 0xd0, 2, 0xa6, 0xa9][(reg - 0x40) as usize],
                0x110 | 0x111 | 0x210 | 0x211 => {
                    let mut blocks = fbr.borrow_mut();
                    let slot = &mut blocks[((reg >> 8) - 1) as usize][(reg & 1) as usize];
                    if write {
                        *slot = value;
                        if reg == 0x211 && (fail_block.replace(false) || fail_restore.get()) {
                            return Err(Error::Timeout);
                        }
                    }
                    u32::from(*slot)
                }
                _ => panic!("unexpected register {reg:#x}"),
            })
        }
        53 => {
            assert_ne!(ioex.get() & 4, 0);
            assert_eq!(cmd.block_size, 512);
            assert_eq!(cmd.block_count, 1);
            assert_eq!(data.len(), 512);
            Ok(0)
        }
        _ => panic!("unexpected command"),
    };
    let mut card = Card::probe(&mut host, 1).unwrap();
    card.set_block_size(1, 64).unwrap();
    assert_eq!(card.set_block_size(2, 512), Err(Error::Timeout));
    assert_eq!(*fbr.borrow(), [[64, 0], [0, 1]]);
    assert_eq!(ioex.get(), 0b1100);
    card.set_block_size(2, 512).unwrap();
    assert_eq!(
        *writes.borrow(),
        [
            (0x110, 64),
            (0x111, 0),
            (0x210, 0),
            (0x211, 2),
            (0x211, 1),
            (0x210, 0),
            (0x211, 2)
        ]
    );
    assert_eq!(
        card.transfer(2, 0, false, false, &mut [0; 512]),
        Err(Error::Range),
        "programming FBR must not authorize transfers"
    );
    assert_eq!(card.enable_function(1, 1), Err(Error::Timeout));
    assert_eq!(ioex.get(), 0b1100);
    assert_eq!(*fbr.borrow(), [[64, 0], [0, 2]]);
    card.enable_function(1, 1).unwrap();
    card.disable_function(2).unwrap();
    assert_eq!(ioex.get(), 0b1010);
    card.enable_function(2, 1).unwrap();
    card.transfer(2, 0, false, false, &mut [0; 512]).unwrap();
    card.release(2).unwrap();
    assert_eq!(ioex.get(), 0b1110);
    assert_eq!(*fbr.borrow(), [[64, 0], [0, 1]]);
    card.release(1).unwrap();
    assert_eq!(ioex.get(), 0b1100);
    assert_eq!(*fbr.borrow(), [[0, 1], [0, 1]]);

    fail_restore.set(true);
    assert_eq!(card.set_block_size(2, 512), Err(Error::RecoveryRequired));
    assert_eq!(ioex.get(), 0b1100);
    assert_eq!(card.direct(0, 2, None), Err(Error::RecoveryRequired));
    assert_eq!(card.enable_function(1, 1), Err(Error::RecoveryRequired));
}

#[test]
fn sdio_function_probe_and_transfer_do_not_issue_disk_commands() {
    use crate::sdio::*;
    let mut commands = Vec::new();
    let mut csr = 0x20;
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
                0x1000e => {
                    if cmd.argument >> 31 != 0 {
                        csr = cmd.argument & 0xff;
                    }
                    csr | 0x40
                }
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
    assert_eq!(
        card.bwfm_chip(|us| {
            assert_eq!(us, 65);
            Ok(())
        })
        .unwrap(),
        (0x4345, 6)
    );
    let mut data = [0; 128];
    card.transfer(1, 0, true, false, &mut data).unwrap();
    assert_eq!(data, [0x55; 128]);
    assert!(card.transfer(1, 0x1ffff, true, false, &mut data).is_err());
    assert!(card.transfer(2, 0, false, false, &mut data).is_err());
    assert_eq!(commands.last(), Some(&53));
    // Three window writes, chip read, clock restore and readback, data read.
    assert_eq!(
        &commands[commands.len() - 7..],
        &[52, 52, 52, 53, 52, 52, 53]
    );
    assert_eq!(csr, 0x20);
}

#[test]
fn sdmmc_region_and_multi_split_blocks_and_byte_tail() {
    use crate::sdio::{Card, Error};
    use core::cell::{Cell, RefCell};

    let seen = RefCell::new(Vec::new());
    let fail = Cell::new(false);
    let mut host = |cmd: crate::EncodedCommand, data: &mut [u8]| match cmd.command >> 8 {
        5 => Ok(0xa0ff8000),
        3 => Ok(0x12340000),
        7 => Ok(0),
        52 => Ok(match (cmd.argument >> 9) & 0x1ffff {
            3 => 2,
            9 => 0x40,
            reg @ 0x40..=0x45 => [0x20, 4, 0xd0, 2, 0xa6, 0xa9][(reg - 0x40) as usize],
            _ => 0,
        }),
        53 => {
            let mut seen = seen.borrow_mut();
            seen.push((cmd.argument, cmd.block_size, cmd.block_count, data.len()));
            if fail.get() && seen.len() == 2 {
                return Ok(0x0800); // R5 ERROR.
            }
            if cmd.argument >> 31 == 0 {
                data.fill(seen.len() as u8);
            } else {
                assert!(data.iter().all(|&b| b == 0xaa));
            }
            Ok(0)
        }
        _ => panic!("unrelated disk command"),
    };
    let mut card = Card::probe(&mut host, 1).unwrap();
    card.enable(1, 64, 1).unwrap();
    let mut data = [0; 66 * 64 + 12];
    assert_eq!(
        card.transfer(1, 0x1f000, true, false, &mut data),
        Err(Error::Range)
    );
    assert!(seen.borrow().is_empty(), "invalid region started I/O");

    card.transfer(1, 0x100, true, false, &mut data).unwrap();
    assert_eq!(
        *seen.borrow(),
        [
            (0x1c020040, 64, 64, 4096),
            (0x1c220002, 64, 2, 128),
            (0x1423000c, 12, 1, 12),
        ]
    );
    for (range, value) in [(0..4096, 1), (4096..4224, 2), (4224..data.len(), 3)] {
        assert!(data[range].iter().all(|&b| b == value));
    }

    seen.borrow_mut().clear();
    data.fill(0xaa);
    card.transfer(1, 0x100, false, true, &mut data).unwrap();
    assert_eq!(
        *seen.borrow(),
        [
            (0x98020040, 64, 64, 4096),
            (0x98020002, 64, 2, 128),
            (0x9002000c, 12, 1, 12),
        ]
    );
    seen.borrow_mut().clear();
    fail.set(true);
    assert_eq!(
        card.transfer(1, 0x100, false, true, &mut data),
        Err(Error::Protocol)
    );
    assert_eq!(seen.borrow().len(), 2, "issued a tail after failed CMD53");
}

#[test]
fn sdio_physical_cis_allows_identification_without_firmware_approval() {
    use crate::sdio::*;
    for (vendor, product, accepted) in [
        (0x02d0u16, 0xa9a6u16, true),
        (0x02d0, 0xa9bf, true),
        (0x02d1, 0xa9a6, false),
        (0x02d0, 0xa9a7, false),
    ] {
        let [v0, v1] = vendor.to_le_bytes();
        let [p0, p1] = product.to_le_bytes();
        let mut host = |cmd: crate::EncodedCommand, _: &mut [u8]| {
            Ok(match cmd.command >> 8 {
                5 => 0xa0ff8000,
                3 => 1 << 16,
                7 => 0,
                52 if cmd.argument >> 31 == 0 => match cmd.argument >> 9 {
                    10 => 0x10,
                    0x1000..=0x1005 => {
                        u32::from([0x20, 4, v0, v1, p0, p1][(cmd.argument >> 9) as usize - 0x1000])
                    }
                    _ => 0,
                },
                _ => panic!("a CIS check must not enable a function"),
            })
        };
        assert_eq!(
            Card::probe(&mut host, 1).map(|card| card.product()),
            if accepted {
                Ok(product)
            } else {
                Err(Error::Manfid(vendor, product))
            }
        );
    }
    for rev in 0..=15 {
        assert!(crate::radio::wifi_firmware(43430, rev, "raspberrypi,4-model-b").is_none());
    }
}

#[test]
fn sdio_chipcommon_waits_for_backplane_clock_and_releases_it() {
    use crate::sdio::*;
    for available in [0x40, 0x80, 0, 1] {
        let mut clock = 0u8;
        let mut polls = 0;
        let mut reads = 0;
        let mut host = |cmd: crate::EncodedCommand, data: &mut [u8]| {
            Ok(match cmd.command >> 8 {
                5 => 0xa0ff8000,
                3 => 1 << 16,
                7 => 0,
                52 => match (cmd.argument >> 9) & 0x1ffff {
                    3 => 2,
                    9 => 0x40,
                    0x40 => 0x20,
                    0x41 => 4,
                    0x42 => 0xd0,
                    0x43 => 2,
                    0x44 => 0x45,
                    0x45 => 0x43,
                    0x1000e => {
                        assert_eq!((cmd.argument >> 28) & 7, 1);
                        if cmd.argument >> 31 != 0 {
                            clock = cmd.argument as u8;
                        } else if clock == 0x28 {
                            polls += 1;
                            assert!(polls <= 1001);
                            if polls >= 2 {
                                return Ok(0x28 | available);
                            }
                        }
                        u32::from(clock)
                    }
                    0x1000a..=0x1000c => {
                        assert_eq!(clock, 0x21);
                        0
                    }
                    _ => 0,
                },
                53 => {
                    assert_eq!(cmd.argument, 0x1500_0004);
                    assert_eq!(clock, 0x21);
                    reads += 1;
                    data.copy_from_slice(&0x1006_4345u32.to_le_bytes());
                    0
                }
                _ => panic!(),
            })
        };
        let mut card = Card::probe(&mut host, 1).unwrap();
        card.enable(1, 64, 1).unwrap();
        let mut waited = 0;
        let result = card.bwfm_chip(|us| {
            waited += us;
            Ok(())
        });
        match available {
            0 => assert_eq!(result, Err(Error::Timeout)),
            1 => assert_eq!(result, Err(Error::Protocol)),
            _ => assert_eq!(result, Ok((0x4345, 6))),
        }
        if result.is_ok() {
            let failure = card.with_alp(|_| Ok(()), |_, _| Err::<(), _>(Error::RecoveryRequired));
            assert_eq!(failure, Err(Error::RecoveryRequired));
            assert_eq!(card.direct(1, 0, None), Err(Error::RecoveryRequired));
        }
        assert_eq!(clock, 0);
        assert_eq!(waited, if available >= 0x40 { 65 } else { 0 });
        assert_eq!(reads, usize::from(available >= 0x40));
    }
}

#[test]
fn sdio_pi4_clock_rejection_is_distinct_from_card_rejection() {
    use crate::sdio::*;
    let mut regs = [0u32; 64];
    regs[63] = 1 << 16;
    let clock = initialize_host(&mut |reg, _| Ok(regs[reg / 4]), 250_000_000, || {
        Err(Error::Timeout)
    })
    .unwrap_err();
    let ocr = Card::probe(&mut |_, _| Ok(0x10ff8000), 1).err().unwrap();
    assert_eq!(clock, Error::Clock(250_000_000, 1));
    assert_eq!(ocr, Error::Ocr(0x10ff8000));
    regs[63] = 2 << 16;
    let rate = initialize_host(
        &mut |reg, val| {
            if let Some(word) = val {
                regs[reg / 4] = if reg == 0x2c {
                    (word & 0xffffff) | ((word & 1) << 1)
                } else {
                    word
                };
            }
            Ok(regs[reg / 4])
        },
        250_000_000,
        || Err(Error::Timeout),
    )
    .unwrap();
    assert_eq!(rate, 250_000_000 / 626);
    assert_eq!(regs[11] & 0xffc0, 0x3940);
}

#[test]
fn sdio_probe_preserves_rejected_ocr_and_manfid() {
    use crate::sdio::*;
    let reject = |ocr, vendor, product| {
        let mut host = |cmd: crate::command::EncodedCommand, _: &mut [u8]| {
            Ok(match cmd.command >> 8 {
                5 => ocr,
                3 => 1 << 16,
                7 => 0,
                52 => {
                    assert_eq!(cmd.argument >> 31, 0);
                    match cmd.argument >> 9 {
                        9 => 0x40,
                        0x40 => 0x20,
                        0x41 => 4,
                        0x42 => vendor,
                        0x43 => 2,
                        0x44 => product,
                        0x45 => 0x43,
                        _ => 0,
                    }
                }
                _ => panic!("unexpected command"),
            })
        };
        Card::probe(&mut host, 1).err().unwrap()
    };
    assert_eq!(reject(0xa0000000, 0, 0), Error::Ocr(0xa0000000));
    assert_eq!(reject(0x90ff8000, 0, 0), Error::Ocr(0x90ff8000));
    assert_eq!(
        reject(0xa0ff8000, 0xd0, 0x46),
        Error::Manfid(0x02d0, 0x4346)
    );
    assert_eq!(
        reject(0xa0ff8000, 0xcf, 0x45),
        Error::Manfid(0x02cf, 0x4345)
    );
}

#[test]
#[cfg(feature = "bwfm")]
fn bwfm_discovery_requires_complete_distinct_cores_and_bounded_reads() {
    use crate::{chip::discover, sdio::Error};
    let rom = [
        0x80001, 0x80001, 0x18000005, 0x18100085, 0x81201, 0x4001, 3, 0x18001005, 0x181010c5,
        0x82901, 0x80001, 0x18002005, 0x18102085, 0x83e01, 0x4001, 3, 0x18005005, 0x181050c5, 15,
    ];
    let scan = |words: &[u32], fail: usize| {
        let mut count = 0;
        discover((0x4345, 6), |addr| match addr {
            0x18000000 => Ok(0x10064345),
            0x180000fc => Ok(0x180ff000),
            0x180ff000..=0x180ffffc => {
                let i = ((addr - 0x180ff000) / 4) as usize;
                count += 1;
                assert!(count <= 1024);
                if i == fail {
                    return Err(Error::Timeout);
                }
                Ok(words.get(i).copied().unwrap_or(0))
            }
            _ => panic!("read beyond EROM"),
        })
    };
    let cores = scan(&rom, usize::MAX).unwrap();
    assert_eq!(cores.cpu.base, 0x18005000);
    assert_eq!(cores.cpu.wrapper, 0x18105000);
    assert_eq!(cores.sdio.base, 0x18002000);
    for i in 0..rom.len() {
        assert_eq!(scan(&rom, i).err(), Some(Error::Timeout));
    }
    for (index, value) in [
        (0, 0x82901),
        (1, 3),
        (4, 0x83e01),
        (9, 0x12301),
        (16, 0x18002005),
        (17, 0x181010c5),
        (18, 0),
    ] {
        let mut bad = rom;
        bad[index] = value;
        assert!(scan(&bad, usize::MAX).is_err());
    }
}

#[test]
#[cfg(feature = "bwfm")]
fn bwfm_activation_writes_vector_before_releasing_halted_cr4() {
    use crate::{
        chip::{Core, Cores},
        sdio::Error,
    };
    let cpu = Core {
        base: 0x18005000,
        wrapper: 0x18105000,
    };
    let cores = Cores {
        cpu,
        sdio: Core {
            base: 0x18003000,
            wrapper: 0x18103000,
        },
        d11: Core::default(),
    };
    for (halted, vector_read, expected) in [
        (false, 0xdeadbeef, Err(Error::Protocol)),
        (true, 0, Err(Error::Firmware)),
        (true, 0xdeadbeef, Ok(())),
    ] {
        let mut ctl = if halted { 33 } else { 1 };
        let mut reset = 0;
        let mut vector_written = false;
        let mut writes = 0;
        let result = cores.activate(
            0xdeadbeef,
            |addr, write| {
                writes += usize::from(write.is_some());
                match (addr, write) {
                    (0x18105408, None) => Ok(ctl),
                    (0x18105800, None) => Ok(reset),
                    (0x18003020, Some(u32::MAX)) => Ok(0),
                    (0, Some(0xdeadbeef)) => {
                        vector_written = true;
                        Ok(0)
                    }
                    (0, None) => Ok(vector_read),
                    (0x18105408, Some(value)) => {
                        assert!(vector_written && vector_read == 0xdeadbeef);
                        ctl = value;
                        Ok(0)
                    }
                    (0x18105800, Some(value)) => {
                        reset = value;
                        Ok(0)
                    }
                    _ => panic!(),
                }
            },
            |_| Ok(()),
        );
        assert_eq!(result, expected);
        assert_eq!(
            writes,
            if !halted {
                0
            } else if vector_read == 0 {
                2
            } else {
                7
            }
        );
        assert_eq!(
            (ctl, reset),
            (if expected.is_ok() || !halted { 1 } else { 33 }, 0)
        );
    }
}

#[test]
#[cfg(feature = "bwfm")]
fn bwfm_passive_reset_requires_readback_and_halts_on_timeout() {
    use crate::{chip::Core, sdio::Error};
    let core = Core {
        base: 0x18005000,
        wrapper: 0x18105000,
    };
    for stuck in [false, true] {
        let mut ctl = 1;
        let mut reset = 0;
        let mut waits = 0;
        let mut reads = 0;
        let result = core.reset(
            0,
            32,
            |addr, write| {
                reads += 1;
                assert!(reads < 350);
                match (addr, write) {
                    (0x18105408, Some(value)) => {
                        ctl = value;
                        Ok(0)
                    }
                    (0x18105408, None) => Ok(ctl),
                    (0x18105800, Some(value)) => {
                        if !stuck {
                            reset = value;
                        }
                        Ok(0)
                    }
                    (0x18105800, None) => Ok(reset),
                    _ => panic!(),
                }
            },
            |us| {
                waits += us;
                Ok(())
            },
        );
        if stuck {
            assert_eq!(result, Err(Error::Timeout));
            assert_eq!(waits, 20);
        } else {
            assert_eq!(result, Ok(()));
            assert_eq!((ctl, reset, waits), (33, 0, 80));
        }
    }
}

#[test]
#[cfg(feature = "bwfm")]
fn bwfm_tcm_requires_halted_cpu_and_counts_both_bank_groups() {
    use crate::{chip::Core, sdio::Error};
    let cpu = Core {
        base: 0x18005000,
        wrapper: 0x18105000,
    };
    for (ioctl, cap, expected) in [
        (1, 0x12, Err(Error::Protocol)),
        (33, 0, Err(Error::Range)),
        (33, 0x12, Ok(0xc0000)),
        (33, 0x22, Err(Error::Range)),
    ] {
        let mut bank = 0;
        assert_eq!(
            cpu.tcm(|addr, write| match (addr, write) {
                (0x18105408, None) => Ok(ioctl),
                (0x18105800, None) => Ok(0),
                (0x18005004, None) => Ok(cap),
                (0x18005040, Some(i)) => {
                    assert_eq!(bank, i);
                    bank += 1;
                    Ok(0)
                }
                (0x18005044, None) => Ok(31),
                _ => panic!(),
            }),
            expected
        );
        if ioctl == 1 {
            assert_eq!(bank, 0);
        }
    }
}

#[test]
fn sdpcm_control_fifo_returns_only_the_matching_reply_after_credit_update() {
    use crate::sdio::{Error, Sdpcm};
    let mut bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 })).unwrap();
    let mut frame = [0; 1536];
    let mut input = [0xa5; 16];
    let mut calls = 0;
    let mut wait = 0;
    let n = bus.exchange_control(
        &mut input,
        16,
        &mut frame,
        |write, b| {
            calls += 1;
            match calls {
                1 => {
                    assert!(write);
                    assert_eq!(&b[12..28], &[0xa5; 16]);
                }
                2 => {
                    assert!(!write);
                    b.fill(0);
                }
                3 => {
                    assert!(!write);
                    b.copy_from_slice(&[12, 0, 243, 255, 0, 0, 0, 12, 0, 2, 0, 0]);
                }
                4 => {
                    assert!(!write);
                    b.copy_from_slice(&[28, 0, 227, 255, 1, 0, 0, 12, 0, 2, 0, 0]);
                }
                5 => {
                    assert!(!write);
                    b.fill(0x5a);
                }
                _ => panic!(),
            }
            Ok(())
        },
        || {
            wait += 1;
            Ok(())
        },
    );
    assert_eq!(n, Ok(16));
    assert_eq!(input, [0x5a; 16]);
    assert_eq!(bus.credits(), 1);
    assert_eq!(wait, 2);
    assert_eq!(
        bus.exchange_control(
            &mut input,
            16,
            &mut frame,
            |write, b| {
                if !write {
                    b.fill(0);
                }
                Ok(())
            },
            || Err(Error::Timeout)
        ),
        Err(Error::Timeout)
    );
}

#[test]
fn sdpcm_function2_preserves_fixed_reads_and_incrementing_padded_writes() {
    use crate::sdio::*;
    let mut regs = [0u8; 0x112];
    let mut seen = Vec::new();
    let mut fail = false;
    let mut chunks = 0;
    let mut host = |cmd: crate::EncodedCommand, data: &mut [u8]| match cmd.command >> 8 {
        5 => Ok(0xa0ff8000),
        3 => Ok(0x12340000),
        7 => Ok(0),
        52 => {
            let reg = ((cmd.argument >> 9) & 0x1ffff) as usize;
            Ok(match reg {
                3 => 6,
                9 => 0x40,
                10 | 11 => 0,
                0x40 => 0x20,
                0x41 => 4,
                0x42 => 0xd0,
                0x43 => 2,
                0x44 => 0x45,
                0x45 => 0x43,
                0x210 | 0x211 | 2 => {
                    let slot = &mut regs[if reg == 2 { 2 } else { reg - 0x100 }];
                    if cmd.argument >> 31 != 0 {
                        *slot = cmd.argument as u8;
                    }
                    u32::from(*slot)
                }
                0x1000a..=0x1000c => 0,
                _ => panic!("CMD52 {reg:x}"),
            })
        }
        53 => {
            seen.push((cmd.argument, data.len()));
            chunks += 1;
            if chunks == 5 {
                fail = true;
                return Err(Error::Timeout);
            }
            Ok(0)
        }
        _ => panic!(),
    };
    let mut card = Card::probe(&mut host, 1).unwrap();
    card.enable(2, 512, 1).unwrap();
    assert_eq!(card.frame_fifo(true, &mut [0; 16]), Ok(()));
    assert_eq!(card.frame_fifo(false, &mut [0; 1032]), Ok(()));
    assert_eq!(card.frame_fifo(false, &mut [0; 12]), Ok(()));
    assert_eq!(
        card.frame_fifo(true, &mut [0; 512]),
        Err(Error::RecoveryRequired)
    );
    assert_eq!(card.direct(2, 0, None), Err(Error::RecoveryRequired));
    assert!(fail);
    assert_eq!(
        seen,
        [
            (0xa5000010, 16),
            (0x29000002, 1024),
            (0x21000008, 8),
            (0x2100000c, 12),
            (0xad000001, 512)
        ]
    );
}

#[test]
fn sdpcm_fifo_reads_exactly_one_padded_frame_and_recognizes_empty() {
    use crate::sdio::{Error, Sdpcm};
    let mut bus = Sdpcm::start(1, |r, _| Ok(if r == 0x20 { 128 } else { 0x40008 })).unwrap();
    let mut scratch = [0; 32];
    for (header, expected) in [
        ([0; 12], Ok(None)),
        (
            [12, 0, 243, 255, 0, 0, 0, 12, 0, 2, 0, 0],
            Ok(Some((0, &[][..]))),
        ),
        (
            [13, 0, 242, 255, 1, 0, 0, 12, 0, 3, 0, 0],
            Ok(Some((0, &[0x5a][..]))),
        ),
        (
            [13, 0, 241, 255, 2, 0, 0, 12, 0, 3, 0, 0],
            Err(Error::Protocol),
        ),
        (
            [33, 0, 222, 255, 2, 0, 0, 12, 0, 3, 0, 0],
            Err(Error::Range),
        ),
    ] {
        let mut reads = 0;
        assert_eq!(
            bus.receive_fifo(&mut scratch, |part| {
                reads += 1;
                match reads {
                    1 => part.copy_from_slice(&header),
                    2 => {
                        assert_eq!(part.len(), 4);
                        part.fill(0x5a);
                    }
                    _ => panic!(),
                }
                Ok(())
            }),
            expected
        );
        assert_eq!(
            reads,
            if expected == Ok(Some((0, &[0x5a][..]))) {
                2
            } else {
                1
            }
        );
    }
    assert_eq!(bus.credits(), 3);
}

#[test]
fn read_acl_buffers_rejects_empty_or_malformed_capacity() {
    use crate::bluetooth::{Error, acl_buffers};
    for (size, slots, extra) in [(0, 1, 0), (27, 0, 0), (27, 1, 1), (27, 1, 0)] {
        let result = acl_buffers(&mut |_, event, _| {
            event[..14].copy_from_slice(&[
                4,
                14,
                11 + extra,
                1,
                5,
                16,
                0,
                size,
                0,
                0,
                slots,
                0,
                0,
                0,
            ]);
            Ok(14 + usize::from(extra))
        });
        if (size, slots, extra) == (27, 1, 0) {
            assert_eq!(result, Ok((27, 1)));
        } else {
            assert_eq!(result, Err(Error::Completion));
        }
    }
}

#[test]
fn aux_transition_checks_divider_ack_and_version() {
    use crate::bluetooth::{Aux, AuxInterrupt, Error, Timing};
    use std::collections::VecDeque;
    const CLOCK: u32 = 250_000_000;
    for (baud, divisor) in [(115200, 270), (230400, 135), (921600, 33), (1500000, 20)] {
        assert_eq!(Timing::calculate(CLOCK, baud).unwrap().divisor, divisor);
    }
    for (clock, baud) in [
        (CLOCK, 0),
        (CLOCK, 2_000_000),
        (CLOCK, 3_000_000),
        (400_000_000, 921600),
    ] {
        assert!(Timing::calculate(clock, baud).is_err());
    }
    struct Irq;
    impl AuxInterrupt for Irq {
        fn wait(&mut self, _: u32) -> Result<(), Error> {
            Ok(())
        }
        fn ack(&mut self) -> Result<(), Error> {
            Ok(())
        }
    }
    for failure in 0..=2 {
        let mut regs = [0u32; 32];
        let mut tx = Vec::new();
        let mut rx = VecDeque::new();
        let aux = Aux::new(|offset: usize, v| {
            if let Some(word) = v {
                regs[offset / 4] = word;
                if offset == 0x40 {
                    tx.push(word as u8);
                    if tx.len() == 10 {
                        assert_eq!(tx, [1, 0x18, 0xfc, 6, 0, 0, 0, 16, 14, 0]);
                        assert_eq!(regs[26], 0);
                        rx.extend([4, 14, 4, 1, 24, 252, u8::from(failure == 1)]);
                    } else if tx.len() == 14 {
                        assert_eq!(regs[26], 33);
                        assert_eq!(&tx[10..], &[1, 1, 16, 0]);
                        rx.extend([
                            4,
                            14,
                            12,
                            1,
                            1,
                            16,
                            u8::from(failure == 2),
                            1,
                            2,
                            3,
                            4,
                            5,
                            6,
                            7,
                            8,
                        ]);
                    }
                }
                return Ok(0);
            }
            match offset {
                0x54 => Ok(0x60 | u32::from(!rx.is_empty())),
                0x40 => Ok(u32::from(rx.pop_front().unwrap())),
                _ => Ok(regs[offset / 4]),
            }
        });
        let mut stream = aux.receive_irq().unwrap();
        assert_eq!(
            stream.retime(CLOCK, 921600, &mut Irq, || Ok(100)).is_ok(),
            failure == 0
        );
        drop(stream);
        assert_eq!(regs[0x44 / 4], 0);
        assert_eq!(tx.len(), if failure == 1 { 10 } else { 14 });
    }
}

#[test]
fn aux_irq_exchange_acks_only_drained_or_masked_uart() {
    use crate::bluetooth::{Aux, AuxInterrupt, Error};
    use core::cell::RefCell;
    use std::collections::VecDeque;
    #[derive(Default)]
    struct State {
        rx: VecDeque<u8>,
        tx: Vec<u8>,
        ier: u32,
        waits: usize,
        acks: usize,
    }
    struct Irq<'a>(&'a RefCell<State>);
    impl AuxInterrupt for Irq<'_> {
        fn wait(&mut self, _: u32) -> Result<(), Error> {
            let mut s = self.0.borrow_mut();
            assert_eq!(s.ier, 1);
            assert_eq!(s.tx, [1, 3, 12, 0]);
            assert!(s.rx.is_empty());
            match s.waits {
                0 => s.rx.extend([4, 14]),
                1 => s.rx.extend([4, 1, 3, 12, 0]),
                _ => panic!(),
            }
            s.waits += 1;
            Ok(())
        }
        fn ack(&mut self) -> Result<(), Error> {
            let mut s = self.0.borrow_mut();
            assert!(s.rx.is_empty());
            assert_eq!(s.ier, u32::from(s.acks == 0));
            s.acks += 1;
            Ok(())
        }
    }
    let s = RefCell::new(State::default());
    let mut aux = Aux::new(|offset, value| {
        let mut s = s.borrow_mut();
        match (offset, value) {
            (0x44, Some(value)) => {
                s.ier = value;
                Ok(0)
            }
            (0x40, Some(value)) => {
                s.tx.push(value as u8);
                Ok(0)
            }
            (0x54, None) => Ok(0x20 | u32::from(!s.rx.is_empty())),
            (0x40, None) => Ok(u32::from(s.rx.pop_front().unwrap())),
            _ => panic!(),
        }
    });
    let mut event = [0; 7];
    assert_eq!(
        aux.exchange_irq(&[1, 3, 12, 0], &mut event, || Ok(100), &mut Irq(&s)),
        Ok(7)
    );
    assert_eq!(event, [4, 14, 4, 1, 3, 12, 0]);
    assert_eq!((s.borrow().waits, s.borrow().acks), (2, 2));
}

#[test]
fn aux_tx_irq_retains_partial_frame_and_masks_only_tx_when_done() {
    use crate::bluetooth::{Aux, Error};
    use core::cell::{Cell, RefCell};
    let ier = Cell::new(0);
    let room = Cell::new(false);
    let fault = Cell::new(false);
    let bytes = RefCell::new(Vec::new());
    let mut uart = Aux::new(|offset, value| match (offset, value) {
        (0x44, Some(value)) => {
            ier.set(value);
            Ok(0)
        }
        (0x54, None) => Ok(if room.get() { 0x20 } else { 0 }),
        (0x40, Some(value)) => {
            if fault.get() {
                return Err(Error::Timeout);
            }
            bytes.borrow_mut().push(value as u8);
            room.set(false);
            Ok(0)
        }
        _ => panic!(),
    })
    .receive_irq()
    .unwrap();
    assert_eq!(uart.queue_tx(&[1, 3, 12, 0]), Ok(true));
    assert_eq!(ier.get(), 3);
    assert_eq!(uart.queue_tx(&[1, 5, 16, 0]), Ok(false));
    assert_eq!(uart.drain_tx(3), Ok(0));
    for (index, expected) in [1, 3, 12, 0].into_iter().enumerate() {
        room.set(true);
        assert_eq!(uart.drain_tx(2), Ok(1));
        assert_eq!(bytes.borrow()[index], expected);
        assert_eq!(ier.get(), if index == 3 { 1 } else { 3 });
    }
    assert_eq!(uart.drain_tx(2), Ok(0));
    assert_eq!(uart.queue_tx(&[1, 5, 16, 0]), Ok(true));
    room.set(true);
    assert_eq!(uart.drain_tx(3), Ok(1));
    room.set(true);
    fault.set(true);
    assert_eq!(uart.drain_tx(3), Err(Error::Timeout));
    assert_eq!(uart.drain_tx(3), Err(Error::Transport));
    assert_eq!(&*bytes.borrow(), &[1, 3, 12, 0, 1]);
    assert_eq!(uart.queue_tx(&[1, 3, 12, 0]), Err(Error::Transport));
    assert_eq!(ier.get(), 0);
}

#[test]
fn aux_rx_irq_is_bounded_and_leaves_spi_alone() {
    use crate::bluetooth::{Aux, Error};
    use core::cell::Cell;
    let pending = Cell::new(6);
    let msr = Cell::new(0);
    let ier = Cell::new(0);
    let reads = Cell::new(0);
    let mut rx = Aux::new(|offset, value| match (offset, value) {
        (0x44, Some(v)) => {
            ier.set(v);
            Ok(0)
        }
        (0, None) => Ok(pending.get()),
        (0x58, None) => Ok(msr.get()),
        (0x54, None) => Ok(if reads.get() == 3 { 2 } else { 1 }),
        (0x40, None) => {
            reads.set(reads.get() + 1);
            Ok(reads.get())
        }
        _ => panic!("unexpected register {offset:x}"),
    })
    .receive_irq()
    .unwrap();
    assert_eq!(ier.get(), 1);
    assert_eq!(rx.clear_to_send(), Ok(false));
    msr.set(1 << 4);
    assert_eq!(rx.clear_to_send(), Ok(true));
    let mut b = [0; 2];
    assert_eq!(rx.drain(&mut b), Ok(0));
    pending.set(7);
    assert_eq!(rx.drain(&mut b), Ok(2));
    assert_eq!(b, [1, 2]);
    assert_eq!(rx.drain(&mut b), Err(Error::Overrun));
    assert_eq!(ier.get(), 0);
    pending.set(6);
    assert_eq!(rx.drain(&mut b), Err(Error::Transport));
}

#[test]
fn aux_bootstrap_deadline_also_bounds_continuous_progress() {
    use crate::bluetooth::{Aux, Error};
    let mut incoming = [4, 14, 4, 1, 3, 12, 0].into_iter();
    let mut sent = Vec::new();
    let mut port = Aux::new(|offset, value| match (offset, value) {
        (0x54, None) => Ok(0x21),
        (0x40, None) => Ok(incoming.next().unwrap()),
        (0x40, Some(byte)) => {
            sent.push(byte);
            Ok(0)
        }
        _ => panic!(),
    });
    let mut budget = 6;
    let mut event = [0; 258];
    assert_eq!(
        port.exchange(&[1, 3, 12, 0], &mut event, || {
            budget -= 1;
            if budget < 0 {
                Err(Error::Timeout)
            } else {
                Ok(())
            }
        }),
        Err(Error::Timeout)
    );
    assert_eq!(sent, [1, 3, 12, 0]);
    assert_eq!(incoming.len(), 5);
    assert_eq!(event, [0; 258]);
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
    // BCM2711 table 13: RX/TX enabled, hardware RTS/CTS, both active low.
    // The physical 0x0f configuration left RTS high with an empty RX FIFO.
    assert_eq!(regs[0x60 / 4], 0xcf);
}

#[test]
fn bluetooth_rejects_truncated_local_name_even_when_prefix_matches() {
    use crate::bluetooth::*;
    let mut vendor = false;
    let result = initialize(
        &mut |frame, out, _| {
            vendor |= frame[2] == 0xfc;
            let response = if frame[1] == 20 {
                b"BCM4345C0".as_slice()
            } else {
                &[]
            };
            out[..7].copy_from_slice(&[4, 14, 4 + response.len() as u8, 1, frame[1], frame[2], 0]);
            out[7..7 + response.len()].copy_from_slice(response);
            Ok(7 + response.len())
        },
        b"BCM4345C0",
        &[0x4e, 0xfc, 0],
        |_| {},
    );
    assert!(!vendor, "truncated local name authorized a vendor command");
    assert_eq!(result, Err(Error::Completion));
}

#[test]
fn bluetooth_checks_identity_before_first_patch_record() {
    use crate::bluetooth::*;
    let mut events = vec![vec![4, 14, 4, 1, 3, 12, 0], {
        let mut reply = vec![4, 14, 252, 1, 20, 12, 0, b'B', b'A', b'D', 0];
        reply.resize(255, 0);
        reply
    }]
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
    let package = crate::firmware::Package::verify(include_bytes!(
        "../../../proprietary/firmware/cypress/SHA256SUMS"
    ))
    .unwrap();
    for board in ["raspberrypi,3-model-b-plus", "raspberrypi,4-model-b"] {
        assert!(
            download(
                &package,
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
